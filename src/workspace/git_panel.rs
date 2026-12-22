//! The Changes page, after Zed's Git panel: changed files under Staged and
//! Unstaged (a file staged in part is under both), each with a checkbox that
//! moves it across, its line counts on that side, and a commit box underneath.
use super::ui::*;
use super::*;
use crate::{
    git::{self, Operation},
    icons::Glyph,
};
use gpui_component::{Selectable, 
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    scroll::ScrollableElement,
    input::{Textarea, TextareaState},
};

/// The commit message field. It grows with its text until the box is given a
/// height by dragging its top edge; then it fills that height and scrolls.
pub(super) fn commit_input(fixed: bool, window: &mut Window, cx: &mut Context<Workspace>) -> Entity<TextareaState> {
    let input = cx.new(|cx| {
        let input = TextareaState::new(window, cx).placeholder("Commit message…");
        if fixed { input.rows(2) } else { input.auto_grow(2, 5) }
    });
    cx.observe(&input, |_, _, cx| cx.notify()).detach();
    input
}

/// The commit box's top edge, while it is dragged. Nothing follows the cursor.
#[derive(Clone)]
struct CommitEdge;
impl Render for CommitEdge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A raised, bordered button with an optional icon, as in a native toolbar.
fn bar_button(colors: Palette, id: &'static str, glyph: Option<IconName>, text: impl Into<SharedString>, enabled: bool) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(24.))
        .px(px(9.))
        .gap(px(5.))
        .flex_shrink_0()
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(colors.popover_border))
        .bg(rgb(colors.hover))
        .shadow_xs()
        .text_size(px(crate::theme::scaled_ui(12.5)))
        .text_color(rgb(colors.text))
        .when_some(glyph, |s, g| s.child(icon(g).size(px(13.)).text_color(rgb(colors.muted))))
        .child(text.into())
        .when(enabled, |s| s.cursor_pointer().hover(|s| s.bg(rgb(colors.popover_hover))).active(|s| s.bg(rgb(colors.border))))
        .when(!enabled, |s| s.opacity(0.5))
}

/// The sync button's menu: each step it can take, on its own.
fn sync_menu(workspace: &Workspace, weak: WeakEntity<Workspace>, _: &App) -> Vec<crate::menu::Entry> {
    let Some(snapshot) = workspace.git_snapshot() else { return Vec::new() };
    let free = !workspace.git_busy && snapshot.state.is_none() && snapshot.conflicts() == 0;
    let tracked = snapshot.upstream.is_some();
    let (ahead, behind) = (snapshot.ahead, snapshot.behind);
    let item = |label: &'static str, glyph: gpui_component::Icon, count: usize, enabled: bool, operation: Operation| {
        let weak = weak.clone();
        let item = crate::menu::Item::new(label).icon(glyph).disabled(!enabled).on_click(move |_, cx| {
            let _ = weak.update(cx, |s, cx| s.git_operation(operation.clone(), cx));
        });
        crate::menu::Entry::Item(if count > 0 { item.detail(count.to_string()) } else { item })
    };
    vec![
        item("Fetch", Glyph::RotateCcw.into(), 0, free, Operation::Fetch),
        crate::menu::Entry::Separator,
        item("Pull", IconName::ArrowDown.into(), behind, free && tracked, Operation::Pull { rebase: false }),
        item("Pull (rebase)", IconName::ArrowDown.into(), behind, free && tracked, Operation::Pull { rebase: true }),
        item("Push", IconName::ArrowUp.into(), ahead, free && snapshot.can_push(), Operation::Push),
        crate::menu::Entry::Separator,
        item("Sync", IconName::ChevronsUpDown.into(), 0, free && tracked, Operation::Sync),
    ]
    .into_iter()
    .chain(snapshot.state.map(|state| {
        let busy = workspace.git_busy;
        let label = match state {
            git::InProgress::Merge => "Abort merge",
            git::InProgress::Rebase => "Abort rebase",
            git::InProgress::CherryPick => "Abort cherry-pick",
            git::InProgress::Revert => "Abort revert",
        };
        crate::menu::Entry::Item(crate::menu::Item::new(label).icon(IconName::CircleX).disabled(busy).on_click(move |window, cx| {
            let _ = weak.update(cx, |s, cx| s.abort_in_progress(state, window, cx));
        }))
    }).into_iter().flat_map(|item| [crate::menu::Entry::Separator, item]))
    .collect()
}

/// Where a line of a conflicted file sits.
#[derive(Clone, Copy, PartialEq)]
enum Region {
    Plain,
    Current,
    Incoming,
}
/// A row of the conflict view: a line of the file, one of a conflict's
/// marker lines, or the actions above a conflict.
enum ConflictRow {
    Line { number: usize, text: SharedString, region: Region },
    Marker { number: usize, text: SharedString, region: Region, note: Option<&'static str> },
    Actions(usize),
}
impl ConflictRow {
    fn number(&self) -> Option<usize> {
        match self {
            ConflictRow::Line { number, .. } | ConflictRow::Marker { number, .. } => Some(*number),
            ConflictRow::Actions(_) => None,
        }
    }
}
/// A conflicted file's rows, numbered as its lines are, and its conflicts in order.
fn conflict_rows(text: &str) -> (Vec<ConflictRow>, Vec<git::ConflictBlock>) {
    let shown = |line: &str| SharedString::from(line.trim_end_matches(['\n', '\r']).replace('\t', "    "));
    let (mut rows, mut blocks, mut number) = (Vec::new(), Vec::new(), 0);
    for piece in git::conflict_pieces(text) {
        match piece {
            git::ConflictPiece::Text(plain) => {
                for l in plain.split_inclusive('\n') {
                    number += 1;
                    rows.push(ConflictRow::Line { number, text: shown(l), region: Region::Plain });
                }
            }
            git::ConflictPiece::Block(block) => {
                rows.push(ConflictRow::Actions(blocks.len()));
                // The marker lines as they are in the file; a base section (diff3) is passed over.
                let mut region = Region::Current;
                for l in block.raw_lines() {
                    number += 1;
                    let (text, marker) = (shown(l), l.starts_with("<<<<<<<") || l.starts_with("=======") || l.starts_with(">>>>>>>") || l.starts_with("|||||||"));
                    if l.starts_with("|||||||") {
                        region = Region::Plain;
                    }
                    if marker {
                        let note = if l.starts_with("<<<<<<<") {
                            Some("(Current Change)")
                        } else if l.starts_with(">>>>>>>") {
                            Some("(Incoming Change)")
                        } else {
                            None
                        };
                        let marked = if l.starts_with(">>>>>>>") { Region::Incoming } else if l.starts_with("<<<<<<<") { Region::Current } else { Region::Plain };
                        rows.push(ConflictRow::Marker { number, text, region: marked, note });
                        if l.starts_with("=======") {
                            region = Region::Incoming;
                        }
                    } else if region != Region::Plain {
                        rows.push(ConflictRow::Line { number, text, region });
                    }
                }
                blocks.push(block);
            }
        }
    }
    (rows, blocks)
}

/// What an operation is called when it fails, in a toast and the output tab.
/// The anchor the branch switcher opens at.
const BRANCH_SWITCHER: &str = "git-branch-switcher";
/// The anchor the sync button's menu opens at.
const SYNC_MENU: &str = "git-sync-menu";

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn operation_name(operation: &Operation) -> &'static str {
    match operation {
        Operation::Stage(_) => "Stage",
        Operation::Unstage(_) => "Unstage",
        Operation::Commit(_) => "Commit",
        Operation::Push => "Push",
        Operation::Fetch => "Fetch",
        Operation::Pull { .. } => "Pull",
        Operation::Sync => "Sync",
        Operation::TakeSide { .. } => "Resolve",
        Operation::Abort(_) => "Abort",
        Operation::Continue(_) => "Continue",
        Operation::Amend { .. } => "Amend",
        Operation::UndoCommit => "Undo commit",
        Operation::Discard { .. } => "Discard",
        Operation::Stash { .. } => "Stash",
        Operation::StashPop(_) => "Stash pop",
        Operation::StashApply(_) => "Stash apply",
        Operation::StashDrop(_) => "Stash drop",
        Operation::Switch(_) | Operation::SwitchRemote(_) => "Switch branch",
        Operation::CreateBranch(_) => "Create branch",
    }
}

/// What the agent is asked, around the changes.
fn commit_prompt(changes: &str) -> String {
    format!(
        "Write a git commit message for the changes below, following Conventional Commits: \
a `type(scope): summary` subject line (types such as feat, fix, refactor, perf, docs, test, build, ci, chore, style), \
in the imperative, lowercase, no trailing period, at most 72 characters; the scope only when one area clearly owns the change. \
Add a body after a blank line only when the subject can't carry the why, wrapped at 72 columns. \
Answer from the diff alone; don't run tools or read files. Reply with the commit message only: no preamble, \
no quotes, no code fences.\n\n<changes>\n{changes}\n</changes>"
    )
}

/// The reply without fences or a preamble an agent may add anyway.
fn tidy_commit_message(reply: &str) -> Option<String> {
    let mut text = reply.trim();
    if let Some(inner) = text.strip_prefix("```") {
        // Past the fence's language tag, up to the closing fence.
        let inner = inner.split_once('\n').map_or("", |(_, rest)| rest);
        text = inner.rsplit_once("```").map_or(inner, |(body, _)| body).trim();
    }
    let text = text.trim_matches('`').trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// A checkbox: on under Staged, off under Unstaged.
fn tick(colors: Palette, id: impl Into<ElementId>, on: bool, enabled: bool) -> Stateful<Div> {
    row()
        .id(id)
        .size(px(14.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(4.))
        .map(|s| {
            if on {
                s.bg(rgb(colors.blue)).text_color(rgb(colors.primary_text)).child(icon(IconName::Check).size(px(11.)))
            } else {
                s.border_1().border_color(rgb(colors.quiet)).bg(rgb(colors.background))
            }
        })
        .map(|s| if enabled { s.cursor_pointer() } else { s.opacity(0.5) })
}

/// A file's status letter in its change's colour.
fn status_color(colors: Palette, status: u8) -> u32 {
    match status {
        b'A' | b'?' => colors.green,
        b'D' | b'U' => colors.red,
        b'R' | b'C' => colors.blue,
        _ => colors.amber,
    }
}

/// Whether two paths name the same folder, however they are spelled.
fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || dunce::canonicalize(a).ok().zip(dunce::canonicalize(b).ok()).is_some_and(|(a, b)| a == b)
}

/// What a checkbox does: unstage what is under Staged, stage what is under Unstaged.
fn toggle_operation(entries: &[&git::Entry], staged: bool) -> Operation {
    let mut seen = std::collections::HashSet::new();
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        for path in if staged { entry.paths() } else { entry.stage_paths() } {
            if seen.insert(path.clone()) {
                paths.push(path);
            }
        }
    }
    if staged { Operation::Unstage(paths) } else { Operation::Stage(paths) }
}

/// The Changes page's sections: conflicts are settled in the editor first, then staged from Unstaged.
#[derive(Clone, Copy, PartialEq)]
enum Section {
    Conflicts,
    Staged,
    Unstaged,
}
impl Section {
    const ALL: [Section; 3] = [Section::Conflicts, Section::Staged, Section::Unstaged];
    fn title(self) -> &'static str {
        match self {
            Section::Conflicts => "Conflicts",
            Section::Staged => "Staged",
            Section::Unstaged => "Unstaged",
        }
    }
    fn holds(self, e: &git::Entry) -> bool {
        match self {
            Section::Conflicts => e.conflict(),
            Section::Staged => e.staged(),
            Section::Unstaged => e.unstaged() && !e.conflict(),
        }
    }
    fn entries(self, snapshot: &git::Snapshot) -> Vec<&git::Entry> {
        snapshot.entries.iter().filter(|e| self.holds(e)).collect()
    }
}

/// Rows a section draws; an unignored build folder can put tens of thousands
/// of files in one, and drawing them all stalls every frame.
const MAX_ROWS: usize = 300;

impl Workspace {
    /// Keep what a failed Git command printed for the output tab, refresh the
    /// tab if it's open, and say so in a toast rather than in the panel.
    pub(super) fn git_failed(&mut self, folder: PathBuf, what: &'static str, output: String, cx: &mut Context<Self>) {
        let failure = super::toast::GitFailure::new(what, output);
        let detail = failure.summary();
        self.git_errors.insert(folder.clone(), failure);
        self.show_toast(format!("{what} failed"), detail, Some(super::toast::ToastAction::GitOutput(folder)), cx);
    }

    /// A Git command stopped on conflicts: keep what it printed, say so, and
    /// bring up the Changes page, where they are listed first.
    fn git_stopped(&mut self, folder: PathBuf, what: &'static str, conflicts: usize, output: String, cx: &mut Context<Self>) {
        self.git_errors.insert(folder.clone(), super::toast::GitFailure::new(what, output));
        let detail = format!("{conflicts} file{} to settle, listed under Changes", if conflicts == 1 { "" } else { "s" });
        self.show_toast(format!("{what} stopped on conflicts"), Some(detail.into()), Some(super::toast::ToastAction::GitOutput(folder)), cx);
        self.side_open = true;
        self.side = Side::Changes;
        self.git_changes_scroll.set_offset(point(px(0.), px(0.)));
    }

    /// Fetch the showing repository's remote now and then, unasked, so the
    /// sync button knows of commits to pull. Failures (offline, no access) pass quietly.
    pub(super) fn fetch_quietly(&mut self, cx: &mut Context<Self>) {
        const EVERY: Duration = Duration::from_secs(180);
        let Some(snapshot) = self.git_snapshot() else { return };
        if !self.window_active || self.git_busy || self.git_fetching || snapshot.upstream.is_none() || snapshot.state.is_some() {
            return;
        }
        let root = snapshot.root.clone();
        if self.git_fetched.get(&root).is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        self.git_fetched.insert(root.clone(), std::time::Instant::now());
        self.git_fetching = true;
        cx.spawn(async move |this, cx| {
            let _ = cx.background_executor().spawn(async move { git::fetch_quietly(&root) }).await;
            let _ = this.update(cx, |s, cx| {
                s.git_fetching = false;
                s.refresh_git(cx);
            });
        })
        .detach();
    }

    /// The folder whose repository the Changes page shows.
    pub(super) fn git_folder(&self) -> Option<PathBuf> {
        let roots = self.current_project().roots();
        self.git_repo
            .clone()
            .filter(|r| roots.contains(r) || self.submodule_parent(r).is_some())
            .or_else(|| roots.into_iter().next())
    }
    /// Each project folder with the submodules checked out in its repository.
    fn git_repos(&self) -> Vec<(PathBuf, Vec<PathBuf>)> {
        self.current_project()
            .roots()
            .into_iter()
            .map(|root| {
                let subs = self.git_snapshots.get(&self.git_tree_for(&root)).and_then(|r| r.as_ref().ok()).map(|s| s.submodules.clone()).unwrap_or_default();
                (root, subs)
            })
            .collect()
    }
    /// The project folder whose repository has `path` checked out as a submodule.
    fn submodule_parent(&self, path: &Path) -> Option<PathBuf> {
        self.git_repos().into_iter().find(|(_, subs)| subs.iter().any(|s| s == path)).map(|(root, _)| root)
    }
    /// Show a repository on the Changes page: a project folder or one of its submodules.
    pub(super) fn show_git_repo(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.git_repo = Some(path);
        self.refresh_git(cx);
        cx.notify();
    }
    /// The checkout the Changes page shows for a project folder: one picked
    /// here, else the worktree the thread's agent reported, else the folder.
    pub(super) fn git_tree_for(&self, folder: &Path) -> PathBuf {
        let thread = self.current_thread();
        let key = (thread.map(|t| t.id), folder.to_path_buf());
        self.git_picks
            .get(&key)
            .or_else(|| thread?.worktrees.get(folder))
            // A worktree removed since falls back to the folder.
            .filter(|tree| tree.is_dir())
            .cloned()
            .unwrap_or_else(|| folder.to_path_buf())
    }
    pub(super) fn git_tree(&self) -> Option<PathBuf> {
        self.git_folder().map(|f| self.git_tree_for(&f))
    }
    /// Every checkout the Changes page may show: the project's folders and the worktrees chosen for them.
    fn git_trees(&self) -> Vec<PathBuf> {
        let mut trees = self.current_project().roots();
        // A submodule being shown is read too.
        let shown = self.git_folder().into_iter();
        for folder in trees.clone().into_iter().chain(shown) {
            let tree = self.git_tree_for(&folder);
            for path in [folder, tree] {
                if !trees.contains(&path) {
                    trees.push(path);
                }
            }
        }
        trees
    }
    pub(super) fn git_snapshot(&self) -> Option<&git::Snapshot> {
        self.git_snapshots.get(&self.git_tree()?)?.as_ref().ok()
    }
    /// Keep the Changes page current: refresh when the file watcher sees
    /// something `git status` would, and whenever the window comes forward, in
    /// case an event was missed. Without a watcher, poll instead.
    pub(super) fn start_git_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match crate::git_watch::Watcher::new() {
            Ok((watcher, mut changes)) => {
                self.git_watch = Some(watcher);
                cx.spawn(async move |this, cx| {
                    while changes.next().await.is_some() {
                        // A save, checkout or build is a burst of events: let it
                        // settle a moment and refresh once for all of it.
                        cx.background_executor().timer(Duration::from_millis(150)).await;
                        let Ok(cost) = this.update(cx, |s, _| s.git_refresh_cost) else { break };
                        let wait = (cost * 2).min(Duration::from_secs(3));
                        if wait > Duration::from_millis(50) {
                            cx.background_executor().timer(wait).await;
                        }
                        while changes.try_recv().is_ok() {}
                        if this.update(cx, |s, cx| s.refresh_git(cx)).is_err() {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(_) => {
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        if this.update(cx, |s, cx| s.refresh_git(cx)).is_err() {
                            break;
                        }
                    }
                })
                .detach();
            }
        }
        cx.observe_window_activation(window, |s, window, cx| {
            if window.is_window_active() {
                s.refresh_git(cx);
            }
        })
        .detach();
        // A quiet window still learns of new commits on the remote.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(60)).await;
                if this
                    .update(cx, |s, cx| {
                        s.fetch_quietly(cx);
                        s.check_for_update(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        self.refresh_git(cx);
    }
    /// Watch the folders showing, and the repositories found in them.
    fn sync_git_watch(&mut self) {
        let folders = self.git_trees();
        let repos = folders
            .iter()
            .filter_map(|f| self.git_snapshots.get(f)?.as_ref().ok())
            .map(|s| (s.root.clone(), s.git_dir.clone()))
            .collect();
        if let Some(watch) = &mut self.git_watch {
            watch.set(folders, repos);
        }
    }
    /// Read one file's diff straight away from the snapshot already in hand:
    /// a couple of blob reads, rather than waiting on a whole refresh (status
    /// of every folder, counts, log, stashes) or one already under way.
    pub(super) fn load_git_diff(&mut self, path: PathBuf, staged: bool, cx: &mut Context<Self>) {
        let found = self.git_snapshots.values().filter_map(|s| s.as_ref().ok()).find_map(|s| {
            let relative = path.strip_prefix(&s.root).ok()?;
            let entry = s.entries.iter().find(|e| e.path == relative && if staged { e.staged() } else { e.unstaged() })?;
            Some((s.root.clone(), entry.clone()))
        });
        // Not in the last snapshot: the refresh that follows settles it.
        let Some((root, entry)) = found else { return };
        cx.spawn(async move |this, cx| {
            let diff = cx.background_executor().spawn(async move { git::diff(&root, &entry, staged) }).await;
            let _ = this.update(cx, |s, cx| {
                // A refresh may have landed a newer reading meanwhile.
                s.git_diffs.entry((path, staged)).or_insert(diff);
                cx.notify();
            });
        })
        .detach();
    }
    /// A change tab follows its file across when it is staged or unstaged whole:
    /// a tab on a side with nothing left turns to the other side, if that one
    /// has the change and isn't open in a tab of its own already.
    fn follow_git_diffs(&mut self, cx: &mut Context<Self>) {
        let has = |s: &Self, path: &Path, staged: bool| {
            s.git_snapshots.values().filter_map(|s| s.as_ref().ok()).find(|s| path.starts_with(&s.root)).map(|snapshot| {
                let relative = path.strip_prefix(&snapshot.root).unwrap_or(path);
                snapshot.entries.iter().any(|e| e.path == relative && if staged { e.staged() } else { e.unstaged() })
            })
        };
        for i in 0..self.tabs.len() {
            let TabKind::GitDiff(path, staged) = self.tabs[i].kind.clone() else { continue };
            // Unknown until the file's repository has been read.
            if has(self, &path, staged) != Some(false) || has(self, &path, !staged) != Some(true) {
                continue;
            }
            let flipped = TabKind::GitDiff(path.clone(), !staged);
            if self.tabs.iter().any(|t| t.kind == flipped) {
                continue;
            }
            self.tabs[i].kind = flipped;
            self.git_diffs.remove(&(path.clone(), staged));
            if !self.git_diffs.contains_key(&(path.clone(), !staged)) {
                self.load_git_diff(path, !staged, cx);
            }
        }
    }
    /// Read every folder of the project again (each shows its branch), and the
    /// diff in the open tab.
    pub(super) fn refresh_git(&mut self, cx: &mut Context<Self>) {
        // The watcher that wakes this also catches open files changing.
        self.lsp_sync(cx);
        if self.git_refreshing || self.git_busy {
            self.git_queued = true;
            return;
        }
        let roots = self.git_trees();
        if roots.is_empty() {
            self.sync_git_watch();
            return;
        }
        self.git_refreshing = true;
        self.git_queued = false;
        let revision = self.git_revision;
        let selected = match &self.tabs[self.active].kind {
            TabKind::GitDiff(path, staged) => Some((path.clone(), *staged)),
            _ => None,
        };
        let started = std::time::Instant::now();
        cx.spawn(async move |this, cx| {
            let (snapshots, diff) = cx
                .background_executor()
                .spawn(async move {
                    let snapshots: Vec<_> = roots.into_iter().map(|root| {
                        let snapshot = git::snapshot(&root);
                        (root, snapshot)
                    }).collect();
                    let diff = selected.map(|(path, staged)| {
                        let found = snapshots.iter().filter_map(|(_, s)| s.as_ref().ok()).find_map(|s| {
                            let relative = path.strip_prefix(&s.root).ok()?;
                            s.entries
                                .iter()
                                .find(|e| e.path == relative && if staged { e.staged() } else { e.unstaged() })
                                .map(|e| (s, e))
                        });
                        let result = match found {
                            Some((snapshot, entry)) => git::diff(&snapshot.root, entry, staged),
                            None => Err(format!("Nothing {} in this file now.", if staged { "staged" } else { "unstaged" })),
                        };
                        ((path, staged), result)
                    });
                    (snapshots, diff)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.git_refreshing = false;
                s.git_refresh_cost = started.elapsed();
                if revision != s.git_revision {
                    s.refresh_git(cx);
                    return;
                }
                s.git_snapshots.extend(snapshots);
                if let Some((key, diff)) = diff {
                    s.git_diffs.insert(key, diff);
                }
                s.follow_git_diffs(cx);
                s.sync_git_watch();
                // The same events add and remove files in the Files page.
                s.refresh_listings(cx);
                // Commits and edits move open files' marks and blame, and history.
                s.diff_blame.borrow_mut().clear();
                s.refresh_histories(cx);
                let open: Vec<PathBuf> = s.files.keys().cloned().collect();
                s.load_files_git(open, cx);
                if s.git_queued {
                    s.refresh_git(cx);
                }
                s.fetch_quietly(cx);
                // A commit or pull in Chat's own repository is a build to install.
                s.check_for_update(cx);
                cx.notify();
            });
        })
        .detach();
    }
    /// `git init` a folder that isn't in a repository yet.
    fn git_init(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if self.git_busy {
            return;
        }
        self.git_busy = true;
        self.git_revision += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let target = folder.clone();
            let result = cx.background_executor().spawn(async move { git::init(&target) }).await;
            let _ = this.update(cx, |s, cx| {
                s.git_busy = false;
                s.git_revision += 1;
                if let Err(error) = result {
                    s.git_failed(folder, "Init", error, cx);
                }
                s.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn git_operation(&mut self, operation: Operation, cx: &mut Context<Self>) {
        if self.git_busy {
            return;
        }
        let Some(root) = self.git_snapshot().map(|s| s.root.clone()) else {
            return;
        };
        let Some(folder) = self.git_tree() else {
            return;
        };
        self.git_busy = true;
        self.git_running = Some(match &operation {
            Operation::Commit(_) | Operation::Amend { .. } => GitRunning::Commit,
            Operation::Push => GitRunning::Push,
            Operation::Pull { .. } => GitRunning::Pull,
            Operation::Sync => GitRunning::Sync,
            Operation::Fetch => GitRunning::Fetch,
            Operation::UndoCommit => GitRunning::Undo,
            Operation::Stash { .. } | Operation::StashPop(_) | Operation::StashApply(_) | Operation::StashDrop(_) => GitRunning::Stash,
            Operation::Switch(_) | Operation::SwitchRemote(_) | Operation::CreateBranch(_) => GitRunning::Branch,
            _ => GitRunning::Other,
        });
        self.stash_drop_armed = None;
        self.discard_armed = None;
        self.git_revision += 1;
        cx.notify();
        let what = operation_name(&operation);
        // These stop partway when both sides changed the same lines: not a failure, but work to do.
        let stops = matches!(operation, Operation::Pull { .. } | Operation::Sync | Operation::Continue(_) | Operation::StashPop(_) | Operation::StashApply(_));
        let committed = match &operation {
            Operation::Commit(message) | Operation::Amend { message, .. } => Some(message.clone()),
            _ => None,
        };
        let amended = matches!(operation, Operation::Amend { .. });
        let pushing = matches!(operation, Operation::Push | Operation::Sync);
        let undone = matches!(operation, Operation::UndoCommit)
            .then(|| self.git_snapshot().and_then(|s| s.last_commit.as_ref()).map(|c| c.message.clone()))
            .flatten();
        cx.spawn(async move |this, cx| {
            let (result, conflicts) = cx
                .background_executor()
                .spawn(async move {
                    let result = git::operate(&root, operation);
                    let conflicts = if stops && result.is_err() { git::conflicted(&root) } else { 0 };
                    (result, conflicts)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.git_busy = false;
                s.git_running = None;
                s.git_revision += 1;
                match result {
                    Err(error) if conflicts > 0 => s.git_stopped(folder, what, conflicts, error, cx),
                    Err(error) => s.git_failed(folder, what, error, cx),
                    Ok(()) => {
                        if amended {
                            s.amend = false;
                            s.amend_drop.clear();
                        }
                        s.clear_commit_message = committed;
                        s.restore_commit_message = undone;
                        if pushing {
                            s.throw_confetti(cx);
                        }
                    }
                }
                s.git_diffs.clear();
                s.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Have the default agent write a Conventional Commits message for what is
    /// staged (or every change, when nothing is) and put it in the commit box.
    /// Asking again while it writes stops it.
    fn write_commit_message(&mut self, cx: &mut Context<Self>) {
        if self.commit_writing.take().is_some() {
            cx.notify();
            return;
        }
        let (Some(root), Some(folder)) = (self.git_snapshot().map(|s| s.root.clone()), self.git_tree()) else {
            return;
        };
        let Some(spec) = self.settings.agents.get(self.settings.agent).cloned() else {
            return;
        };
        let task = cx.spawn({
            let folder = folder.clone();
            async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let changes = git::changes_for_message(&root, 60_000)?;
                        let reply = crate::agent::ask_once(spec, root, commit_prompt(&changes)).await?;
                        tidy_commit_message(&reply).ok_or_else(|| "The agent didn't write a message".to_string())
                    })
                    .await;
                let _ = this.update(cx, |s, cx| {
                    s.commit_writing = None;
                    match result {
                        Ok(message) => s.written_commit_message = Some((folder, message)),
                        Err(error) => s.git_failed(folder, "Writing a commit message", error, cx),
                    }
                    cx.notify();
                });
            }
        });
        self.commit_writing = Some((folder, task));
        cx.notify();
    }

    /// With several folders, which one the Changes page shows.
    fn folder_picker(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let repos = self.git_repos();
        if repos.len() < 2 && repos.iter().all(|(_, subs)| subs.is_empty()) {
            return None;
        }
        let current = self.git_folder();
        let nested = current.as_deref().is_some_and(|c| self.submodule_parent(c).is_some());
        let folder = current.as_ref().map(|f| crate::model::folder_name(f)).unwrap_or_default();
        let trigger = row()
            .id("repo-button")
            .debug_selector(|| "git-repo-button".into())
            .h(px(22.))
            .px(px(6.))
            .gap(px(5.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)))
            .child(if nested { icon(Glyph::Submodule) } else { icon(IconName::Folder) }.size(px(13.)).text_color(rgb(colors.muted)))
            .child(div().font_weight(FontWeight::MEDIUM).child(folder))
            .child(icon(IconName::ChevronDown).size(px(11.)).text_color(rgb(colors.quiet)));
        Some(self.popover_trigger("repo", trigger, Anchor::TopLeft, 280., None, move |s, weak, _| {
            let current = s.git_folder();
            let mut entries = vec![crate::menu::Entry::Label("Repository".into())];
            // Its branch, and how many files changed.
            let detail = |path: &PathBuf| {
                let snapshot = s.git_snapshots.get(&s.git_tree_for(path)).and_then(|r| r.as_ref().ok())?;
                let n = snapshot.entries.len();
                Some(if n == 0 { snapshot.branch.clone() } else { format!("{} · {n}", snapshot.branch) })
            };
            for (root, subs) in s.git_repos() {
                let rows = std::iter::once((root, false)).chain(subs.into_iter().map(|sub| (sub, true)));
                for (path, sub) in rows {
                    // A submodule sits under its parent.
                    let mut item = crate::menu::Item::new(crate::model::folder_name(&path))
                        .indent(u8::from(sub))
                        .icon(if sub { gpui_component::Icon::from(Glyph::Submodule) } else { gpui_component::Icon::from(IconName::Folder) })
                        .checked(current.as_ref() == Some(&path));
                    if let Some(detail) = detail(&path) {
                        item = item.detail(detail).keep_detail_end();
                    } else if sub {
                        item = item.detail("submodule");
                    }
                    let weak = weak.clone();
                    entries.push(crate::menu::Entry::Item(item.on_click(move |_, cx| {
                        let _ = weak.update(cx, |s, cx| s.show_git_repo(path.clone(), cx));
                    })));
                }
            }
            entries
        }, cx))
    }

    /// Which checkout of the folder's repository to show. The thread's agent
    /// moves this when it reports working in another worktree.
    fn worktree_picker(&self, colors: Palette, folder: &Path, snapshot: &git::Snapshot, cx: &mut Context<Self>) -> Div {
        let reported = self.current_thread().and_then(|t| t.worktrees.get(folder)).cloned();
        let main = snapshot.worktrees.first().is_none_or(|w| w.path == snapshot.root);
        let name = if main { "main".to_string() } else { crate::model::folder_name(&snapshot.root) };
        let following = reported.as_ref().is_some_and(|r| same_dir(r, &snapshot.root));
        let trigger = row()
            .id("worktree-button")
            .h(px(22.))
            .px(px(6.))
            .gap(px(5.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)))
            .child(icon(Glyph::Worktree).size(px(13.)).text_color(rgb(if main { colors.muted } else { colors.blue })))
            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_color(rgb(if main { colors.text } else { colors.blue })).child(name))
            .when(following, |s| s.child(label(colors, "· this thread").flex_shrink_0().text_size(px(crate::theme::scaled_ui(11.)))))
            .child(icon(IconName::ChevronDown).size(px(11.)).text_color(rgb(colors.quiet)));
        let folder = folder.to_path_buf();
        self.popover_trigger("worktree", trigger, Anchor::TopRight, 300., None, move |s, weak, _| {
            let Some(snapshot) = s.git_snapshots.get(&s.git_tree_for(&folder)).and_then(|r| r.as_ref().ok()) else {
                return Vec::new();
            };
            let thread = s.current_thread().map(|t| t.id);
            let reported = s.current_thread().and_then(|t| t.worktrees.get(&folder)).cloned();
            let mut entries = vec![crate::menu::Entry::Label("Worktrees".into())];
            for (i, tree) in snapshot.worktrees.iter().enumerate() {
                let theirs = reported.as_ref().is_some_and(|r| same_dir(r, &tree.path)) || (i == 0 && reported.is_none());
                let branch = tree.branch.clone().unwrap_or_else(|| "detached".into());
                let detail = if theirs && reported.is_some() { format!("{branch} · this thread") } else { branch };
                let title = if i == 0 { "main".to_string() } else { crate::model::folder_name(&tree.path) };
                // The main checkout is the folder itself, keyed as the project knows it.
                let target = if i == 0 { folder.clone() } else { tree.path.clone() };
                let (weak, folder) = (weak.clone(), folder.clone());
                let item = crate::menu::Item::new(title)
                    .icon(Glyph::Worktree)
                    .detail(detail)
                    .keep_detail_end()
                    .checked(same_dir(&tree.path, &snapshot.root))
                    .on_click(move |_, cx| {
                        let _ = weak.update(cx, |s, cx| {
                            // Picking what the thread would show anyway drops the pick.
                            let default = s.current_thread().and_then(|t| t.worktrees.get(&folder)).cloned().unwrap_or_else(|| folder.clone());
                            if same_dir(&default, &target) {
                                s.git_picks.remove(&(thread, folder.clone()));
                            } else {
                                s.git_picks.insert((thread, folder.clone()), target.clone());
                            }
                            s.refresh_git(cx);
                            cx.notify();
                        });
                    });
                entries.push(crate::menu::Entry::Item(item));
            }
            entries
        }, cx)
    }

    /// Give the commit box a height (`None` lets it grow with its text again),
    /// swapping the field's mode to match while keeping what was typed.
    fn set_commit_height(&mut self, height: Option<f32>, window: &mut Window, cx: &mut Context<Self>) {
        if height.is_some() != self.settings.commit_box_height.is_some() {
            let text = self.commit_message.read(cx).value().to_string();
            let focused = self.commit_message.read(cx).focus_handle(cx).is_focused(window);
            self.commit_message = commit_input(height.is_some(), window, cx);
            self.commit_message.update(cx, |s, cx| {
                s.set_value(text, window, cx);
                if focused {
                    s.focus(window, cx);
                }
            });
        }
        self.settings.commit_box_height = height;
        self.commit_height_unsaved = true;
        cx.notify();
    }

    fn save_commit_height(&mut self) {
        if std::mem::take(&mut self.commit_height_unsaved) {
            let _ = self.settings.save();
        }
    }

    /// While amending, the files the last commit changed, ticked to keep.
    /// Unticked ones leave the commit on Amend; their changes stay uncommitted.
    fn amend_section(&self, colors: Palette, snapshot: &git::Snapshot, cx: &mut Context<Self>) -> Option<Div> {
        let last = snapshot.last_commit.as_ref().filter(|_| self.amend && !snapshot.pushed())?;
        if last.files.is_empty() {
            return None;
        }
        let enabled = !self.git_busy;
        let kept = last.files.iter().filter(|f| !self.amend_drop.contains(&f.path)).count();
        let all: Vec<PathBuf> = last.files.iter().map(|f| f.path.clone()).collect();
        let (adds, dels) = last
            .files
            .iter()
            .filter(|f| !self.amend_drop.contains(&f.path))
            .filter_map(|f| f.stat)
            .fold((0, 0), |(a, d), (x, y)| (a + x, d + y));
        let mut section = col().child(
            row()
                .h(px(30.))
                .px_3()
                .gap_2()
                .child(tick(colors, "amend-section-tick", kept == all.len(), enabled).when(enabled, |s| {
                    s.tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(if kept == 0 { "Keep all" } else { "Take all out" }).build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if kept == 0 {
                                s.amend_drop.clear();
                            } else {
                                s.amend_drop.extend(all.iter().cloned());
                            }
                            cx.notify();
                        }))
                }))
                .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::MEDIUM).text_color(rgb(colors.muted)).child("In last commit"))
                .child(count_badge(colors, kept))
                .child(div().flex_1().h(px(1.)).bg(rgb(colors.row_border)))
                .child(stat(colors, adds, dels)),
        );
        for (i, file) in last.files.iter().enumerate() {
            let dropped = self.amend_drop.contains(&file.path);
            let relative = file.path.to_string_lossy().into_owned();
            let (name, dir) = split_path(&relative);
            let path = file.path.clone();
            let tip = if dropped { "Keep in the commit" } else { "Take out of the commit, keeping its changes" };
            section = section.child(
                row()
                    .id(("amend-file", i))
                    .h(px(26.))
                    .mx_1()
                    .px_2()
                    .gap_2()
                    .rounded(px(5.))
                    .when(dropped, |s| s.opacity(0.6))
                    .child(tick(colors, ("amend-tick", i), !dropped, enabled).when(enabled, |s| {
                        s.tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip).build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if !s.amend_drop.remove(&path) {
                                    s.amend_drop.insert(path.clone());
                                }
                                cx.notify();
                            }))
                    }))
                    .child(
                        line_with_detail(
                            name.to_string(),
                            (!dir.is_empty()).then(|| (SharedString::from(dir.to_string()), Hsla::from(rgb(colors.quiet)))),
                            18.,
                        )
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(if dropped || file.status == b'D' { colors.muted } else { colors.text })),
                    )
                    .when_some(file.stat, |s, (adds, dels)| s.child(stat(colors, adds, dels)))
                    .child(
                        div()
                            .w(px(12.))
                            .flex_shrink_0()
                            .text_center()
                            .mono_font()
                            .text_size(px(crate::theme::scaled_mono(11.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(status_color(colors, file.status)))
                            .child(char::from(file.status).to_string()),
                    ),
            );
        }
        Some(section)
    }

    /// Throws away a whole section's changes. The first click arms it; the
    /// second discards.
    fn discard_button(&self, id: impl Into<ElementId>, section: Section, cx: &mut Context<Self>) -> Button {
        let staged = section == Section::Staged;
        let armed = self.discard_armed == Some(staged);
        let tip = match (armed, staged) {
            (true, _) => chat_core::text!("Click again to discard. Files Git never kept go to the {TRASH}"),
            (false, false) => "Discard all unstaged changes",
            (false, true) => "Discard all changes to these files, staged and unstaged",
        };
        Button::new(id)
            .ghost()
            .xsmall()
            .map(|b| if armed { b.label("Discard?").danger() } else { b.icon(IconName::Undo2) })
            .tooltip(tip)
            .disabled(self.git_busy)
            .on_click(cx.listener(move |s, _, window, cx| {
                // Read on click, not every frame: a section can hold thousands.
                let Some(snapshot) = s.git_snapshot() else { return };
                let entries: Vec<git::Entry> = section.entries(snapshot).into_iter().cloned().collect();
                // Files bound for the Trash get an alert, which is confirmation enough.
                let trashes = entries.iter().any(|e| e.discard_trashes(staged));
                if trashes || s.discard_armed == Some(staged) {
                    s.discard_armed = None;
                    s.confirm_discard(entries, staged, window, cx);
                } else {
                    s.discard_armed = Some(staged);
                    cx.notify();
                }
            }))
    }

    /// Discards, first asking with an alert when files would go to the Trash.
    fn confirm_discard(&mut self, entries: Vec<git::Entry>, staged: bool, window: &mut Window, cx: &mut Context<Self>) {
        let trashed: Vec<&git::Entry> = entries.iter().filter(|e| e.discard_trashes(staged)).collect();
        if trashed.is_empty() {
            self.git_operation(Operation::Discard { entries, staged }, cx);
            return;
        }
        let message = match trashed.as_slice() {
            [one] => format!("Move “{}” to the {}?", one.path.file_name().map_or_else(|| one.path.to_string_lossy(), |n| n.to_string_lossy()), chat_core::platform::TRASH),
            many => format!("Move {} files to the {}?", many.len(), chat_core::platform::TRASH),
        };
        let others = entries.len() - trashed.len();
        let detail = match (trashed.len(), others) {
            (1, 0) => format!("Git has no copy of this file. You can get it back from the {}.", chat_core::platform::TRASH),
            (_, 0) => format!("Git has no copy of these files. You can get them back from the {}.", chat_core::platform::TRASH),
            (_, n) => format!("Git has no copy of them. You can get them back from the {}. Changes to {n} other file{} are discarded too.", chat_core::platform::TRASH, if n == 1 { "" } else { "s" }),
        };
        let answer = window.prompt(PromptLevel::Warning, &message, Some(&detail), &[chat_core::text!("Move to {TRASH}"), "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |s, cx| s.git_operation(Operation::Discard { entries, staged }, cx));
            }
        })
        .detach();
    }

    /// A changed file's right-click menu: the diff menu, and Discard changes,
    /// which asks before throwing anything away.
    fn change_menu(&mut self, path: PathBuf, entry: git::Entry, staged: bool, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let armed = std::rc::Rc::new(std::cell::Cell::new(false));
        let extra: crate::menu::Builder = std::rc::Rc::new(move |cx: &App| {
            let busy = weak.upgrade().is_none_or(|w| w.read(cx).git_busy);
            // Files bound for the Trash are confirmed with an alert; others take a second click.
            let ask = entry.discard_trashes(staged) || armed.get();
            let item = crate::menu::Item::new(if armed.get() { "Click again to discard" } else { "Discard changes" })
                .icon(IconName::Undo2)
                .disabled(busy);
            let item = if ask {
                let weak = weak.clone();
                let entry = entry.clone();
                item.on_click(move |window, cx| {
                    let _ = weak.update(cx, |s, cx| s.confirm_discard(vec![entry.clone()], staged, window, cx));
                })
            } else {
                // Stays open, asking again.
                let armed = armed.clone();
                item.keep_open().on_click(move |_, _| armed.set(true))
            };
            vec![crate::menu::Entry::Item(item)]
        });
        self.diff_menu_with(path, position, Some(extra), window, cx);
    }

    /// The branch checked out, which opens a list to switch to another: a
    /// local one, a remote one (checked out as a new local branch tracking
    /// it), or a new one named from the search text.
    fn branch_switcher(&self, colors: Palette, snapshot: &git::Snapshot, cx: &mut Context<Self>) -> Div {
        let enabled = !self.git_busy;
        let switching = self.git_running == Some(GitRunning::Branch);
        let trigger = div()
            .id(BRANCH_SWITCHER)
            .debug_selector(|| BRANCH_SWITCHER.into())
            .min_w_0()
            .flex_shrink(1.)
            .rounded(px(4.))
            .child(
                branch_chip(colors, if switching { "Switching…".to_string() } else { snapshot.branch.clone() })
                    .flex_shrink(1.)
                    .child(icon(IconName::ChevronDown).size(px(11.)).flex_shrink_0()),
            )
            .when(!self.popover_open(BRANCH_SWITCHER), |s| {
                s.tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Switch branch").build(window, cx))
            })
            .map(|s| if enabled { s.cursor_pointer().hover(|s| s.opacity(0.8)) } else { s.opacity(0.5) });
        if !enabled {
            return div().min_w_0().child(trigger);
        }
        let root = snapshot.root.clone();
        self.popover_trigger(BRANCH_SWITCHER, trigger, Anchor::BottomLeft, 300., Some("Switch to or create a branch…"), move |s, weak, _| {
            use crate::menu::{Entry, Item};
            let Some(snapshot) = s.git_snapshot().filter(|snap| snap.root == root) else { return vec![] };
            let act = |operation: Operation| {
                let weak = weak.clone();
                move |_: &mut Window, cx: &mut App| {
                    let _ = weak.update(cx, |s, cx| s.git_operation(operation.clone(), cx));
                }
            };
            // A branch checked out in another worktree can't be checked out here too.
            let elsewhere: HashSet<String> = snapshot
                .worktrees
                .iter()
                .filter(|w| w.path != snapshot.root)
                .filter_map(|w| w.branch.clone())
                .collect();
            let local = snapshot.local_branches.clone();
            let create = {
                let (weak, local) = (weak.clone(), local.clone());
                Entry::Query(Rc::new(move |typed: &str| {
                    let name = typed.trim().to_string();
                    let item = Item::new(format!("Create branch \"{name}\"")).icon(IconName::Plus);
                    Some(if local.contains(&name) {
                        item.description("A branch with this name already exists").disabled(true)
                    } else if !git::valid_branch_name(&name) {
                        item.description("Not a valid branch name").disabled(true)
                    } else {
                        let weak = weak.clone();
                        item.description("From the current commit, keeping your changes").on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.git_operation(Operation::CreateBranch(name.clone()), cx));
                        })
                    })
                }))
            };
            let mut out = vec![create];
            if !local.is_empty() {
                out.push(Entry::Label("Local".into()));
                for b in &local {
                    let current = *b == snapshot.branch;
                    let mut item = Item::new(b.clone()).icon(Glyph::Branch).checked(current);
                    if elsewhere.contains(b) {
                        item = item.detail("other worktree").disabled(true);
                    } else if !current {
                        item = item.on_click(act(Operation::Switch(b.clone())));
                    }
                    out.push(Entry::Item(item));
                }
            }
            // Remote branches with a local one of the same name are reached through it.
            let remote: Vec<&String> = snapshot
                .remote_branches
                .iter()
                .filter(|r| r.split_once('/').is_none_or(|(_, name)| !local.iter().any(|l| l == name)))
                .collect();
            if !remote.is_empty() {
                out.push(Entry::Label("Remote".into()));
                for r in remote {
                    out.push(Entry::Item(
                        Item::new(r.clone())
                            .icon(Glyph::Branch)
                            
                            .on_click(act(Operation::SwitchRemote(r.clone()))),
                    ));
                }
            }
            out
        }, cx)
    }

    /// Puts changes aside: all of them, untracked files included, or only what is staged.
    fn stash_button(&self, colors: Palette, any: bool, staged: bool, cx: &mut Context<Self>) -> Div {
        let enabled = any && !self.git_busy;
        let trigger = row()
            .id("stash-button")
            .size(px(22.))
            .flex_shrink_0()
            .justify_center()
            .rounded(px(5.))
            .text_color(rgb(colors.muted))
            .child(icon(Glyph::Archive).size(px(13.)))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(if enabled { "Stash changes" } else { "Nothing to stash" }).build(window, cx)
            })
            .map(|s| if enabled { s.cursor_pointer().hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text))) } else { s.opacity(0.5) });
        if !enabled {
            return div().child(trigger);
        }
        self.popover_trigger("stash", trigger, Anchor::BottomRight, 240., None, move |_, weak, _| {
            let all = weak.clone();
            let only = weak.clone();
            vec![
                crate::menu::Entry::Label("Stash".into()),
                crate::menu::Entry::Item(
                    crate::menu::Item::new("Stash all changes")
                        .icon(Glyph::Archive)
                        .description("Untracked files included")
                        .on_click(move |_, cx| {
                            let _ = all.update(cx, |s, cx| s.git_operation(Operation::Stash { staged_only: false }, cx));
                        }),
                ),
                crate::menu::Entry::Item(
                    crate::menu::Item::new("Stash staged changes")
                        .icon(Glyph::Archive)
                        .description("Leaves unstaged and untracked files as they are")
                        .disabled(!staged)
                        .on_click(move |_, cx| {
                            let _ = only.update(cx, |s, cx| s.git_operation(Operation::Stash { staged_only: true }, cx));
                        }),
                ),
            ]
        }, cx)
    }

    /// Stashed changes, newest first: pop one back (removing it), apply it
    /// (keeping it), or drop it, which takes a second click.
    fn stashes_section(&self, colors: Palette, snapshot: &git::Snapshot, cx: &mut Context<Self>) -> Option<Div> {
        if snapshot.stashes.is_empty() {
            return None;
        }
        let busy = self.git_busy;
        let mut section = col().child(
            row()
                .h(px(30.))
                .px_3()
                .gap_2()
                .child(icon(Glyph::Archive).size(px(13.)).text_color(rgb(colors.muted)))
                .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::MEDIUM).text_color(rgb(colors.muted)).child("Stashes"))
                .child(count_badge(colors, snapshot.stashes.len()))
                .child(div().flex_1().h(px(1.)).bg(rgb(colors.row_border))),
        );
        for stash in &snapshot.stashes {
            let index = stash.index;
            let armed = self.stash_drop_armed == Some(index);
            let group = SharedString::from(format!("stash-{index}"));
            let tip = SharedString::from(match &stash.branch {
                Some(branch) => format!("{} · on {branch} · {}", stash.message, stash.when),
                None => format!("{} · {}", stash.message, stash.when),
            });
            let action = |id: &'static str, text: &'static str, tip: &'static str, operation: Operation| {
                Button::new((id, index))
                    .ghost()
                    .xsmall()
                    .label(text)
                    .tooltip(tip)
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, _, cx| s.git_operation(operation.clone(), cx)))
            };
            section = section.child(
                row()
                    .id(("stash", index))
                    .group(group.clone())
                    .h(px(28.))
                    .mx_1()
                    .pl_2()
                    .pr_1()
                    .gap_2()
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                    .child(
                        line_with_detail(
                            if stash.message.is_empty() { "Stashed changes".to_string() } else { stash.message.clone() },
                            stash.branch.clone().map(|b| (SharedString::from(b), Hsla::from(rgb(colors.quiet)))),
                            18.,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    // Its age gives way to the actions on hover.
                    .child(
                        label(colors, stash.when.clone())
                            .flex_shrink_0()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .when(!armed, |s| s.group_hover(group.clone(), |s| s.opacity(0.)).absolute().right(px(8.))),
                    )
                    .child(
                        row()
                            .gap(px(2.))
                            .flex_shrink_0()
                            .when(!armed, |s| s.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.)))
                            .child(action("stash-pop", "Pop", "Restore these changes and remove the stash", Operation::StashPop(index)))
                            .child(action("stash-apply", "Apply", "Restore these changes and keep the stash", Operation::StashApply(index)))
                            .child(
                                Button::new(("stash-drop", index))
                                    .ghost()
                                    .xsmall()
                                    .map(|b| if armed { b.label("Drop?").danger() } else { b.icon(IconName::Delete) })
                                    .tooltip(if armed { "Click again to delete this stash for good" } else { "Delete this stash" })
                                    .disabled(busy)
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if s.stash_drop_armed == Some(index) {
                                            s.git_operation(Operation::StashDrop(index), cx);
                                        } else {
                                            s.stash_drop_armed = Some(index);
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
                    .relative(),
            );
        }
        Some(section)
    }

    /// The push button, which turns to what the branch needs: Pull when the
    /// upstream has commits it lacks, Sync when each has some the other
    /// lacks, else Push. The arrow beside it offers each step on its own.
    fn sync_button(&self, colors: Palette, snapshot: &git::Snapshot, cx: &mut Context<Self>) -> Div {
        // A merge or rebase under way is settled before anything else moves.
        let settled = snapshot.state.is_none() && snapshot.conflicts() == 0;
        let free = !self.git_busy && settled;
        let (ahead, behind) = (snapshot.ahead, snapshot.behind);
        let upstream = snapshot.upstream.clone().unwrap_or_default();
        // The word, then the counts, set smaller and quieter beside it.
        let (glyph, (text, count), tip, operation, enabled): (IconName, (&str, Option<String>), String, Operation, bool) = if snapshot.can_pull() && ahead > 0 {
            (
                IconName::ChevronsUpDown,
                ("Sync", Some(format!("{behind}↓ {ahead}↑"))),
                format!("Pull {behind} commit{} from {upstream}, then push {ahead}", plural(behind)),
                Operation::Sync,
                free,
            )
        } else if snapshot.can_pull() {
            (IconName::ArrowDown, ("Pull", Some(behind.to_string())), format!("Pull {behind} commit{} from {upstream}", plural(behind)), Operation::Pull { rebase: false }, free)
        } else {
            let tip = match (&snapshot.upstream, ahead) {
                _ if snapshot.last_commit.is_none() => "Nothing to push yet".to_string(),
                (None, _) => "Push this branch and track it on the remote".to_string(),
                (Some(up), 0) => format!("Up to date with {up}"),
                (Some(up), n) => format!("Push {n} commit{} to {up}", plural(n)),
            };
            let text = ("Push", (snapshot.upstream.is_some() && ahead > 0).then(|| ahead.to_string()));
            (IconName::ArrowUp, text, tip, Operation::Push, free && snapshot.can_push())
        };
        let (text, count) = match self.git_running {
            Some(GitRunning::Push) => ("Pushing…", None),
            Some(GitRunning::Pull) => ("Pulling…", None),
            Some(GitRunning::Sync) => ("Syncing…", None),
            Some(GitRunning::Fetch) => ("Fetching…", None),
            _ => (text, count),
        };
        let tip: SharedString = if settled { tip.into() } else { "Settle what is under way first".into() };
        let press = |s: Stateful<Div>| s.cursor_pointer().hover(|s| s.bg(rgb(colors.popover_hover))).active(|s| s.bg(rgb(colors.border)));
        let main = row()
            .id("push")
            .debug_selector(|| "git-sync".into())
            .h(px(22.))
            .pl(px(9.))
            .pr(px(8.))
            .gap(px(5.))
            .child(icon(glyph).size(px(13.)).text_color(rgb(colors.muted)))
            .child(text)
            .when_some(count, |s, count| s.child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.muted)).child(count)))
            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
            .map(|s| if enabled { press(s).on_click(cx.listener(move |s, _, _, cx| s.git_operation(operation.clone(), cx))) } else { s.opacity(0.5) });
        let more = press(row().id("sync-more").debug_selector(|| SYNC_MENU.into()).h(px(22.)).w(px(20.)).justify_center())
            .child(icon(IconName::ChevronDown).size(px(11.)).text_color(rgb(colors.muted)))
            .when(!self.popover_open(SYNC_MENU), |s| s.tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Fetch, pull, push or sync").build(window, cx)));
        let menu = self.popover_trigger(SYNC_MENU, more, Anchor::BottomLeft, 180., None, sync_menu, cx);
        let main = self.anchor(super::confetti::ANCHOR, main);
        row()
            .h(px(24.))
            .flex_shrink_0()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .bg(rgb(colors.hover))
            .shadow_xs()
            .overflow_hidden()
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.text))
            .child(main)
            .child(div().w(px(1.)).h(px(22.)).flex_shrink_0().bg(rgb(colors.popover_border)))
            .child(menu)
    }

    /// Give up a merge or rebase under way, once asked: what was settled so far goes.
    fn abort_in_progress(&mut self, state: git::InProgress, window: &mut Window, cx: &mut Context<Self>) {
        let message = format!("Abort the {}?", state.name());
        let answer = window.prompt(PromptLevel::Warning, &message, Some("Everything goes back to how it was before it started, conflicts settled so far included."), &["Abort", "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |s, cx| s.git_operation(Operation::Abort(state), cx));
            }
        })
        .detach();
    }

    /// Settle a conflicted file whole: with one side of it, or (`None`) as it
    /// stands in the working tree, which stages it.
    pub(super) fn settle_file(&mut self, path: &Path, side: Option<git::Side>, cx: &mut Context<Self>) {
        let Some(relative) = self.git_snapshot().and_then(|s| path.strip_prefix(&s.root).ok()).map(Path::to_path_buf) else { return };
        let operation = match side {
            Some(side) => Operation::TakeSide { paths: vec![relative], side },
            None => Operation::Stage(vec![relative]),
        };
        self.git_operation(operation, cx);
    }

    /// Settle one conflict in a file with a side of it, or both.
    pub(super) fn settle_conflict(&mut self, path: PathBuf, index: usize, block: git::ConflictBlock, take: git::Take, cx: &mut Context<Self>) {
        let file = path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { git::resolve_conflict_in(&file, index, &block, take) }).await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(text) => {
                        s.git_diffs.insert((path, false), Ok(git::Diff::Conflict { text: Some(text) }));
                    }
                    Err(error) => {
                        let folder = s.git_tree().unwrap_or(path);
                        s.git_failed(folder, "Resolve", error, cx);
                    }
                }
                s.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Put a request to resolve the conflicts in the composer, the files as
    /// chips, for the agent to be sent on its way or told more first.
    fn resolve_with_agent(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(snapshot) = self.git_snapshot() else { return };
        let files: Vec<PathBuf> = snapshot.entries.iter().filter(|e| e.conflict()).map(|e| snapshot.root.join(&e.path)).collect();
        if files.is_empty() {
            return;
        }
        let doing = snapshot.state.map_or("applying changes".to_string(), |s| format!("a {}", s.name()));
        let root = snapshot.root.clone();
        let mut draft = super::composer::Draft::default();
        draft.push_text(&format!("Git stopped on conflicts during {doing}. Resolve the conflict markers in "));
        const MOST: usize = 12;
        for (i, file) in files.iter().take(MOST).enumerate() {
            if i > 0 {
                draft.push_text(" ");
            }
            draft.push_chip(super::mentions::path_mention(file, Some(&root)));
        }
        if files.len() > MOST {
            draft.push_text(&format!(" and the {} other conflicted files `git status` lists", files.len() - MOST));
        }
        draft.push_text(". Keep what both sides meant where they can live together, and tell me where you had to choose. Don't stage, commit or continue: I'll review first.");
        self.composer.update(cx, |input, cx| input.insert_content(draft, cx));
        self.active = 0;
        if let Some(window) = window {
            self.composer.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// A conflicted file's menu: the ways to settle it.
    fn conflict_menu(&mut self, path: PathBuf, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let busy = weak.upgrade().is_none_or(|w| w.read(cx).git_busy);
            let settle = |label: &'static str, glyph: IconName, description: &'static str, side: Option<git::Side>| {
                let (weak, path) = (weak.clone(), path.clone());
                crate::menu::Entry::Item(crate::menu::Item::new(label).icon(glyph).description(description).disabled(busy).on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| s.settle_file(&path, side, cx));
                }))
            };
            let (open, view, ask) = (weak.clone(), weak.clone(), weak.clone());
            let (conflict, file) = (path.clone(), path.clone());
            vec![
                crate::menu::Entry::Item(crate::menu::Item::new("Open conflict").icon(Glyph::FileDiff).description("Pick a side for each conflict").on_click(move |_, cx| {
                    let _ = open.update(cx, |s, cx| s.open(TabKind::GitDiff(conflict.clone(), false), cx));
                })),
                crate::menu::Entry::Separator,
                settle("Keep current", IconName::ArrowUp, "The whole file as it was checked out", Some(git::Side::Current)),
                settle("Take incoming", IconName::ArrowDown, "The whole file as it was being brought in", Some(git::Side::Incoming)),
                settle("Mark as resolved", IconName::Check, "Stage the file as it stands now", None),
                crate::menu::Entry::Separator,
                crate::menu::Entry::Item(crate::menu::Item::new("Ask agent to resolve").icon(Glyph::Sparkle).on_click(move |_, cx| {
                    let _ = ask.update(cx, |s, cx| s.resolve_with_agent(None, cx));
                })),
                crate::menu::Entry::Item(crate::menu::Item::new("View file").icon(Glyph::FileCode).disabled(!path.is_file()).on_click(move |_, cx| {
                    let _ = view.update(cx, |s, cx| s.open(TabKind::File(file.clone()), cx));
                })),
            ]
        });
        self.open_popover("conflict-menu", position, Anchor::TopLeft, 270., None, build, window, cx);
    }

    /// A conflicted file as VS Code shows one: the whole file, each conflict
    /// tinted in place between its markers, with a row above it to accept
    /// the current side, the incoming one, or both.
    fn conflict_view(&self, path: &Path, text: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(text) = text else {
            return empty(colors, IconName::TriangleAlert, "No lines to pick between", "One side deleted this file, or it isn't text. Accept one side of it whole with the buttons above.").into_any_element();
        };
        let (rows, blocks) = conflict_rows(text);
        if blocks.is_empty() {
            return empty(colors, IconName::CircleCheck, "Every conflict is settled", "Mark the file as resolved to stage it.").into_any_element();
        }
        let (rows, blocks) = (Rc::new(rows), Rc::new(blocks));
        let height = crate::theme::editor_line_height();
        let gutter = (rows.iter().filter_map(ConflictRow::number).max().unwrap_or(1).to_string().len().max(3) as f32) * 8. + 16.;
        let busy = self.git_busy;
        let path = path.to_owned();
        uniform_list(
            SharedString::from(format!("conflict-{}", path.display())),
            rows.len(),
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                let colors = palette(cx);
                range
                    .map(|i| {
                        let line = |number: Option<usize>, text: SharedString, bg: Option<u32>, fg: u32| {
                            row()
                                .h(px(height))
                                .w_full()
                                .when_some(bg, |s, bg| s.bg(rgb(bg)))
                                .child(
                                    div()
                                        .w(px(gutter))
                                        .flex_shrink_0()
                                        .pr_3()
                                        .text_right()
                                        .text_color(rgb(colors.quiet))
                                        .children(number.map(|n| n.to_string())),
                                )
                                .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_color(rgb(fg)).child(text))
                        };
                        match &rows[i] {
                            ConflictRow::Line { number, text, region } => {
                                let bg = match region {
                                    Region::Plain => None,
                                    Region::Current => Some(colors.green_tint),
                                    Region::Incoming => Some(colors.blue_tint),
                                };
                                line(Some(*number), text.clone(), bg, colors.text).into_any_element()
                            }
                            ConflictRow::Marker { number, text, region, note } => {
                                let (bg, hue) = match region {
                                    Region::Current => (colors.green_tint, colors.green),
                                    Region::Incoming => (colors.blue_tint, colors.blue),
                                    Region::Plain => (colors.hover, colors.muted),
                                };
                                line(Some(*number), text.clone(), Some(bg), colors.muted)
                                    .when_some(*note, |s, note| s.child(div().flex_shrink_0().pr_3().text_color(rgb(hue)).font_family(crate::theme::ui_font()).text_size(px(crate::theme::scaled_ui(11.5))).child(note)))
                                    .into_any_element()
                            }
                            ConflictRow::Actions(index) => {
                                let index = *index;
                                let action = |id: &'static str, text: &'static str, take: git::Take| {
                                    let (path, block) = (path.clone(), blocks[index].clone());
                                    div()
                                        .id((id, index))
                                        .text_color(rgb(colors.muted))
                                        .when(!busy, |s| {
                                            s.cursor_pointer()
                                                .hover(|s| s.text_color(rgb(colors.blue)))
                                                .on_click(cx.listener(move |s, _, _, cx| s.settle_conflict(path.clone(), index, block.clone(), take, cx)))
                                        })
                                        .child(text)
                                };
                                let bar = || div().text_color(rgb(colors.quiet)).child("|");
                                row()
                                    .h(px(height))
                                    .w_full()
                                    .gap(px(6.))
                                    .pl(px(gutter))
                                    .font_family(crate::theme::ui_font())
                                    .text_size(px(crate::theme::scaled_ui(11.5)))
                                    .child(action("accept-current", "Accept Current Change", git::Take::Current))
                                    .child(bar())
                                    .child(action("accept-incoming", "Accept Incoming Change", git::Take::Incoming))
                                    .child(bar())
                                    .child(action("accept-both", "Accept Both Changes", git::Take::Both))
                                    .into_any_element()
                            }
                        }
                    })
                    .collect()
            }),
        )
        .map(own_axis)
        .editor_font()
        .py_2()
        .size_full()
        .into_any_element()
    }

    pub(super) fn changes_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let mut page = col().flex_1().min_h_0();
        let Some(folder) = self.git_folder() else {
            return page.child(empty(colors, Glyph::Branch, "No project", "Open a project to see Git changes."));
        };
        let tree = self.git_tree_for(&folder);
        let snapshot = match self.git_snapshots.get(&tree) {
            None => return page.child(row().h(px(34.)).pl_3().pr_1().children(self.folder_picker(colors, cx))).child(label(colors, "Loading Git changes…").p_3()),
            Some(Err(error)) => {
                return page
                    .child(row().h(px(34.)).pl_3().pr_1().children(self.folder_picker(colors, cx)))
                    .child(empty(colors, Glyph::Branch, "Git unavailable", error.clone()).when(error.contains("not a git repository"), |s| {
                        let busy = self.git_busy;
                        s.child(
                            div().pt_2().child(
                                bar_button(colors, "git-init", None, if busy { "Initializing…" } else { "Initialize Repository" }, !busy)
                                    .when(!busy, |s| s.on_click(cx.listener(move |s, _, _, cx| s.git_init(tree.clone(), cx)))),
                            ),
                        )
                    }));
            }
            Some(Ok(s)) => s,
        };
        let visible: Vec<&git::Entry> = snapshot.entries.iter().collect();
        // Each side's lines count once: a file staged in part shows both halves.
        let (adds, dels) = visible
            .iter()
            .flat_map(|e| [e.staged_stat, e.unstaged_stat])
            .flatten()
            .fold((0, 0), |(a, d), (x, y)| (a + x, d + y));
        page = page.child(
            row()
                .flex_shrink_0()
                .h(px(34.))
                .pl_3()
                .pr_1()
                .gap_2()
                .border_b_1()
                .border_color(rgb(colors.row_border))
                .children(self.folder_picker(colors, cx))
                .child(div().flex_1())
                // A long worktree name gives way to the folder beside it.
                .child(self.worktree_picker(colors, &folder, snapshot, cx).flex_shrink(1.).min_w_0()),
        );

        let sections = Section::ALL.map(|section| (section, section.entries(snapshot)));
        let open = match &self.tabs[self.active].kind {
            TabKind::GitDiff(path, staged) => Some((path.clone(), *staged)),
            _ => None,
        };
        let mut list = col().pb_2();
        list = list.children(self.amend_section(colors, snapshot, cx));
        for (n, (section, entries)) in sections.iter().enumerate() {
            let (section, title, staged) = (*section, section.title(), *section == Section::Staged);
            if entries.is_empty() {
                continue;
            }
            let conflicts = section == Section::Conflicts;
            let can_toggle = !self.git_busy && !conflicts;
            let group_tip = if staged { "Unstage all" } else { "Stage all" };
            let (adds, dels) = entries.iter().filter_map(|e| e.stat(staged)).fold((0, 0), |(a, d), (x, y)| (a + x, d + y));
            list = list.child(
                row()
                    .h(px(30.))
                    .px_3()
                    .gap_2()
                    .when(conflicts, |s| s.child(div().size(px(14.)).flex_shrink_0()))
                    .when(!conflicts, |s| {
                        s.child(
                            tick(colors, ("section-tick", n), staged, can_toggle)
                                .when(can_toggle, |s| {
                                    s.tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(group_tip).build(w, cx))
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            let Some(snapshot) = s.git_snapshot() else { return };
                                            let operation = toggle_operation(&section.entries(snapshot), staged);
                                            s.git_operation(operation, cx)
                                        }))
                                }),
                        )
                    })
                    .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::MEDIUM).text_color(rgb(if conflicts { colors.red } else { colors.muted })).child(title))
                    .child(count_badge(colors, entries.len()))
                    .child(div().flex_1().h(px(1.)).bg(rgb(colors.row_border)))
                    .when(!conflicts, |s| {
                        s.child(stat(colors, adds, dels))
                            .child(self.discard_button(("discard-section", n), section, cx))
                    })
                    .when(conflicts, |s| {
                        s.child(
                            Button::new("resolve-with-agent")
                                .icon(IconName::Bot)
                                .ghost()
                                .xsmall()
                                .tooltip("Ask agent to resolve")
                                .on_click(cx.listener(|s, _, window, cx| s.resolve_with_agent(Some(window), cx))),
                        )
                    }),
            );
            for (i, entry) in entries.iter().take(MAX_ROWS).enumerate() {
                let path = snapshot.root.join(&entry.path);
                let status = entry.status(staged);
                let hue = status_color(colors, status);
                let relative = entry.path.to_string_lossy().into_owned();
                let (name, dir) = split_path(&relative);
                let active = open.as_ref() == Some(&(path.clone(), staged));
                let operation = toggle_operation(&[*entry], staged);
                // A submodule stages as a pointer to its checked-out commit, and
                // opens as a repository of its own when it's checked out.
                let submodule = entry.submodule.as_ref();
                let opens = submodule.is_some() && snapshot.submodules.contains(&path);
                let can_toggle = can_toggle && (staged || entry.can_stage());
                let tip = match (submodule.is_some(), staged) {
                    (false, false) => "Stage",
                    (false, true) => "Unstage",
                    (true, false) => "Stage the submodule's new commit",
                    (true, true) => "Unstage the submodule's new commit",
                };
                list = list.child(
                    row()
                        .id(SharedString::from(format!("git-{n}-{i}")))
                        .when(submodule.is_some(), |s| s.debug_selector(|| format!("git-submodule {relative}")))
                        .h(px(26.))
                        .mx_1()
                        .px_2()
                        .gap_2()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(active, |s| s.bg(rgb(colors.selected)))
                        .when(!active, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                        .when(conflicts, |s| s.child(div().size(px(14.)).flex_shrink_0()))
                        .when(!conflicts, |s| {
                            s.child(tick(colors, SharedString::from(format!("tick-{n}-{i}")), staged, can_toggle).when(can_toggle, |s| {
                                s.tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip).build(w, cx))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        // The row behind opens the diff; the box only stages.
                                        cx.stop_propagation();
                                        s.git_operation(operation.clone(), cx)
                                    }))
                            }))
                        })
                        .child(
                            line_with_detail(
                                name.to_string(),
                                (!dir.is_empty()).then(|| (SharedString::from(dir.to_string()), Hsla::from(rgb(colors.quiet)))),
                                18.,
                            )
                            .flex_1()
                            .min_w_0()
                            .text_color(rgb(if status == b'D' { colors.muted } else { colors.text })),
                        )
                        .map(|s| match entry.stat(staged) {
                            _ if conflicts => s,
                            // Edits inside are committed in the submodule; only a new commit stages here.
                            _ if submodule.is_some() => {
                                let summary = submodule.map(|m| m.summary()).unwrap_or_default();
                                let summary = if staged || entry.can_stage() { summary } else { format!("{summary} · commit inside to stage") };
                                s.child(label(colors, summary).text_size(px(crate::theme::scaled_ui(11.))).flex_shrink_0())
                            }
                            Some((adds, dels)) => s.child(stat(colors, adds, dels)),
                            None if status == b'D' => s,
                            None => s.child(label(colors, "binary").text_size(px(crate::theme::scaled_ui(11.)))),
                        })
                        .child(
                            div()
                                .w(px(12.))
                                .flex_shrink_0()
                                .text_center()
                                .mono_font()
                                .text_size(px(crate::theme::scaled_mono(11.)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hue))
                                .child(if status == b'?' { "U".to_string() } else { char::from(status).to_string() }),
                        )
                        .on_mouse_down(MouseButton::Right, {
                            let path = path.clone();
                            // Conflicts are settled, not thrown away, from here.
                            let entry = (!conflicts).then(|| (*entry).clone());
                            cx.listener(move |s, e: &MouseDownEvent, window, cx| match &entry {
                                Some(entry) => s.change_menu(path.clone(), entry.clone(), staged, e.position, window, cx),
                                None => s.conflict_menu(path.clone(), e.position, window, cx),
                            })
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if opens {
                                s.show_git_repo(path.clone(), cx);
                            } else {
                                s.open(TabKind::GitDiff(path.clone(), staged), cx)
                            }
                        })),
                );
            }
            if entries.len() > MAX_ROWS {
                let more = entries.len() - MAX_ROWS;
                list = list.child(
                    label(colors, format!("{more} more file{} not shown", if more == 1 { "" } else { "s" }))
                        .px_3()
                        .py_1()
                        .text_size(px(crate::theme::scaled_ui(11.))),
                );
            }
        }
        if visible.is_empty() {
            list = list.child(empty(
                colors,
                Glyph::FileDiff,
                "Working tree clean",
                "Git changes appear here as files are edited.",
            ));
        }
        list = list.children(self.stashes_section(colors, snapshot, cx));
        page = page.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(div().id("git-changes-list").size_full().overflow_y_scroll().map(own_axis).track_scroll(&self.git_changes_scroll).child(list))
                .vertical_scrollbar(&self.git_changes_scroll),
        );

        let staged = snapshot.entries.iter().filter(|e| e.staged()).count();
        let message = !self.commit_message.read(cx).value().trim().is_empty();
        let conflicted = snapshot.entries.iter().any(|e| e.conflict());
        // A pushed commit is left alone, as with undo: amending it would need a force push.
        let can_amend = snapshot.last_commit.is_some() && !snapshot.pushed();
        let amending = self.amend && can_amend;
        // Only what is staged is committed; nothing is staged on the way. An
        // amend may only reword the message.
        // A merge whose conflicts are settled is committed even if it changed nothing.
        let merging = snapshot.state == Some(git::InProgress::Merge);
        // A rebase, cherry-pick or revert carries on from the same button once settled.
        let carry_on = snapshot.state.filter(|s| *s != git::InProgress::Merge);
        let can_commit = !self.git_busy && !conflicted && (carry_on.is_some() || (message && (staged > 0 || amending || merging)));
        let commit_tip: SharedString = if conflicted {
            "Resolve conflicts before committing".into()
        } else if let Some(state) = carry_on {
            format!("Continue the {}", state.name()).into()
        } else if amending && !message {
            "Enter a commit message".into()
        } else if amending {
            let plural = |n: usize| if n == 1 { "" } else { "s" };
            let dropped = snapshot.last_commit.as_ref().map_or(0, |c| c.files.iter().filter(|f| self.amend_drop.contains(&f.path)).count());
            match (staged, dropped) {
                (0, 0) => "Reword the last commit".into(),
                (n, 0) => format!("Add {n} staged file{} to the last commit", plural(n)).into(),
                (0, d) => format!("Take {d} file{} out of the last commit", plural(d)).into(),
                (n, d) => format!("Add {n} staged file{} and take {d} out of the last commit", plural(n)).into(),
            }
        } else if merging && message {
            "Commit the merge".into()
        } else if staged == 0 {
            "Nothing staged. Tick the files to commit".into()
        } else if !message {
            "Enter a commit message".into()
        } else {
            format!("Commit {staged} staged file{}", if staged == 1 { "" } else { "s" }).into()
        };
        let height = self.settings.commit_box_height;
        let running = self.git_running;
        let last = snapshot.last_commit.clone();
        let pushed = snapshot.pushed();
        let commit_box = col()
            .id("commit-box")
            .relative()
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.background))
            .min_h(px(crate::settings::COMMIT_BOX_MIN))
            .when_some(height, |s, h| s.h(px(h)))
            // The box's bottom stays put, so its height is the distance from
            // the cursor down to it. It can take most of the panel, no more.
            .on_drag_move(cx.listener(|s, e: &DragMoveEvent<CommitEdge>, window, cx| {
                let max = (f32::from(window.viewport_size().height) * 0.7).max(crate::settings::COMMIT_BOX_MIN);
                let h = f32::from(e.bounds.bottom() - e.event.position.y).clamp(crate::settings::COMMIT_BOX_MIN, max).round();
                if s.settings.commit_box_height != Some(h) {
                    s.set_commit_height(Some(h), window, cx);
                }
            }))
            // The drag ends wherever the button comes up.
            .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, _| s.save_commit_height()))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, _| s.save_commit_height()))
            // The top edge: drag to resize, double-click to fit the text again.
            .child(
                div()
                    .id("commit-box-edge")
                    .absolute()
                    .top(px(-3.))
                    .left_0()
                    .right_0()
                    .h(px(6.))
                    .cursor_row_resize()
                    .on_drag(CommitEdge, |edge, _, _, cx| cx.new(|_| edge.clone()))
                    .on_click(cx.listener(|s, e: &ClickEvent, window, cx| {
                        if e.click_count() == 2 {
                            s.set_commit_height(None, window, cx);
                            s.save_commit_height();
                        }
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    // The textarea pads its own text 10px across and 8px down,
                    // so this only makes up the rest: 14px in, 12px from the top.
                    .px(px(4.))
                    .pt(px(4.))
                    .debug_selector(|| "commit-field".into())
                    // Commit messages are set in the code font, as in a terminal.
                    .mono_font()
                    .text_size(px(crate::theme::mono_size()))
                    .child(
                        Textarea::new(&self.commit_message)
                            .appearance(false)
                            .p_0()
                            .mono_font()
                            .text_size(px(crate::theme::mono_size()))
                            .when(height.is_some(), |s| s.h(relative(1.))),
                    ),
            )
            .child(
                row()
                    .h(px(40.))
                    .px(px(10.))
                    .gap(px(8.))
                    // While amending, Push gives way to Amend and Commit to Cancel.
                    .map(|s| if amending {
                        let tip = commit_tip.clone();
                        s.child(
                            bar_button(colors, "amend", Some(IconName::Check), if running == Some(GitRunning::Commit) { "Amending…" } else { "Amend" }, can_commit)
                                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                                .when(can_commit, |s| {
                                    s.on_click(cx.listener(|s, _, _, cx| {
                                        let message = s.commit_message.read(cx).value().to_string();
                                        // Only files still in the commit can be taken out of it.
                                        let files = s.git_snapshot().and_then(|s| s.last_commit.as_ref()).map(|c| c.files.clone()).unwrap_or_default();
                                        let drop = files.into_iter().map(|f| f.path).filter(|p| s.amend_drop.contains(p)).collect();
                                        s.git_operation(Operation::Amend { message, drop }, cx);
                                    }))
                                }),
                        )
                    } else {
                        s.child(self.sync_button(colors, snapshot, cx))
                    })
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap(px(5.))
                            .when(staged > 0, |s| {
                                s.child(label(colors, format!("{staged} file{} staged", if staged == 1 { "" } else { "s" })).truncate())
                            }),
                    )
                    .map(|s| if amending {
                        let last = snapshot.last_commit.as_ref().map(|c| c.message.clone()).unwrap_or_default();
                        s.child(
                            bar_button(colors, "amend-cancel", None, "Cancel", !self.git_busy)
                                .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Stop amending").build(window, cx))
                                .when(!self.git_busy, |s| {
                                    s.on_click(cx.listener(move |s, _, _, cx| {
                                        s.amend = false;
                                        s.amend_drop.clear();
                                        // The last commit's message goes again if it wasn't touched.
                                        s.clear_commit_message = Some(last.clone());
                                        cx.notify();
                                    }))
                                }),
                        )
                    } else {
                        let writing = self.commit_writing.is_some();
                        let can_write = writing || (!self.git_busy && !conflicted && !snapshot.entries.is_empty());
                        let write_tip = if writing {
                            "Writing a commit message… Click to stop"
                        } else if staged > 0 {
                            "Write a commit message for the staged changes"
                        } else {
                            "Write a commit message for all changes"
                        };
                        // One button in two parts: have a message written, and commit.
                        let press = |s: Stateful<Div>| s.cursor_pointer().hover(|s| s.bg(rgb(colors.popover_hover))).active(|s| s.bg(rgb(colors.border)));
                        let glyph = icon(Glyph::MessageSparkle).size(px(14.)).text_color(rgb(if writing { colors.blue } else { colors.muted }));
                        let write = row()
                            .id("write-commit")
                            .h(px(22.))
                            .w(px(28.))
                            .justify_center()
                            .child(match writing.then(|| self.pulse_phase(std::time::Duration::from_millis(900))).flatten() {
                                Some(t) => div().child(glyph).opacity(pulsating_between(0.4, 1.)(t)).into_any_element(),
                                None => glyph.into_any_element(),
                            })
                            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(write_tip).build(window, cx))
                            .map(|s| if can_write { press(s).on_click(cx.listener(|s, _, _, cx| s.write_commit_message(cx))) } else { s.opacity(0.5) });
                        let commit = row()
                            .id("commit")
                            .h(px(22.))
                            .px(px(9.))
                            .child(match (running, carry_on) {
                                (Some(GitRunning::Other), Some(_)) => "Continuing…",
                                (_, Some(_)) => "Continue",
                                (Some(GitRunning::Commit), _) => "Committing…",
                                _ => "Commit",
                            })
                            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(commit_tip.clone()).build(window, cx))
                            .map(|s| if can_commit {
                                press(s).on_click(cx.listener(move |s, _, _, cx| match carry_on {
                                    Some(state) => s.git_operation(Operation::Continue(state), cx),
                                    None => {
                                        let message = s.commit_message.read(cx).value().to_string();
                                        s.git_operation(Operation::Commit(message), cx);
                                    }
                                }))
                            } else {
                                s.opacity(0.5)
                            });
                        s.child(
                            row()
                                .h(px(24.))
                                .flex_shrink_0()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(colors.popover_border))
                                .bg(rgb(colors.hover))
                                .shadow_xs()
                                .overflow_hidden()
                                .text_size(px(crate::theme::scaled_ui(12.5)))
                                .text_color(rgb(colors.text))
                                .child(write)
                                .child(div().w(px(1.)).h(px(22.)).flex_shrink_0().bg(rgb(colors.popover_border)))
                                .child(commit),
                        )
                    })
            );
        // The last commit, with a way to take it back while it is still local.
        let root = snapshot.root.clone();
        let footer = last.map(|last| {
            let undoable = !self.git_busy && !pushed;
            row()
                .flex_shrink_0()
                .h(px(34.))
                .pl(px(6.))
                .pr(px(8.))
                .gap(px(4.))
                .border_t_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.panel))
                .child(
                    Button::new("show-history")
                        .icon(icon(Glyph::Graph).text_color(rgb(colors.muted)))
                        .ghost()
                        .small()
                        .tooltip("Commit graph")
                        .on_click(cx.listener(move |s, _, _, cx| s.open_history(root.clone(), cx))),
                )
                .child(
                    div()
                        .id("last-commit")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .text_color(rgb(colors.text))
                        .child(last.subject().to_string())
                        .tooltip({
                            let message = SharedString::from(last.message.clone());
                            move |window, cx| gpui_component::tooltip::Tooltip::new(message.clone()).build(window, cx)
                        }),
                )
                .child(
                    Button::new("amend-commit")
                        .icon(Glyph::Pencil)
                        .ghost()
                        .small()
                        .disabled(self.git_busy || !can_amend || amending)
                        .tooltip(if !can_amend {
                            "Already pushed, so it can't be amended here"
                        } else if amending {
                            "Amending: edit the message, then Amend"
                        } else {
                            "Amend last commit: reword it, or add what is staged"
                        })
                        .on_click({
                            let message = last.message.clone();
                            cx.listener(move |s, _, _, cx| {
                                s.amend = true;
                                s.amend_drop.clear();
                                // Its message comes up to edit, unless one is being written.
                                s.restore_commit_message = Some(message.clone());
                                cx.notify();
                            })
                        }),
                )
                .child(
                    Button::new("undo-commit")
                        .icon(IconName::Undo2)
                        .ghost()
                        .small()
                        .loading(running == Some(GitRunning::Undo))
                        .disabled(!undoable || amending)
                        .tooltip(if pushed { "Already pushed, so it can't be undone here" } else { "Undo last commit, keeping its changes staged" })
                        .on_click(cx.listener(|s, _, _, cx| s.git_operation(Operation::UndoCommit, cx))),
                )
        });
        // The branch and what changed on it, pinned over the commit message.
        let summary = row()
            .flex_shrink_0()
            .h(px(30.))
            .px_3()
            .gap_2()
            .border_t_1()
            .border_color(rgb(colors.row_border))
            .child(self.branch_switcher(colors, snapshot, cx))
            .child(div().flex_1())
            .when(!visible.is_empty(), |s| {
                s.child(label(colors, format!("{} change{}", visible.len(), if visible.len() == 1 { "" } else { "s" })))
                    .child(stat(colors, adds, dels))
            })
            .child(self.stash_button(colors, !visible.is_empty() && !conflicted, staged > 0, cx));
        page.children(self.detached_warning(colors, snapshot, cx)).child(summary).child(commit_box).children(footer)
    }

    /// Over the commit box when `HEAD` is detached, as a submodule usually is:
    /// a commit here belongs to no branch. Offers a branch already at `HEAD`,
    /// which checks out without moving anything.
    fn detached_warning(&self, colors: Palette, snapshot: &git::Snapshot, cx: &mut Context<Self>) -> Option<Div> {
        if !snapshot.detached || snapshot.state.is_some() {
            return None;
        }
        let branch = snapshot.head_branches.first().cloned();
        let text = if branch.is_some() { "Detached HEAD: commits here won't be on a branch" } else { "Detached HEAD: switch to a branch below before committing" };
        Some(
            row()
                .flex_shrink_0()
                .min_h(px(30.))
                .px_3()
                .py_1()
                .gap_2()
                .border_t_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.amber_tint))
                .child(icon(IconName::TriangleAlert).size(px(13.)).flex_shrink_0().text_color(rgb(colors.amber)))
                .child(label(colors, text).flex_1().min_w_0().text_size(px(crate::theme::scaled_ui(11.))))
                .when_some(branch, |s, branch| {
                    let local = snapshot.local_branches.contains(&branch);
                    let short = if local { branch.clone() } else { branch.split_once('/').map_or(branch.clone(), |(_, b)| b.to_owned()) };
                    s.child(div().debug_selector(|| "git-checkout-head-branch".into()).child(
                        Button::new("checkout-head-branch")
                            .label(format!("Check out {short}"))
                            .ghost()
                            .xsmall()
                            .disabled(self.git_busy)
                            .tooltip(if local { "Switch to this branch: it's already at this commit" } else { "Start a local branch tracking this one: it's already at this commit" })
                            .on_click(cx.listener(move |s, _, _, cx| {
                                let operation = if local { Operation::Switch(branch.clone()) } else { Operation::SwitchRemote(branch.clone()) };
                                s.git_operation(operation, cx)
                            })),
                    ))
                }),
        )
    }

    pub(super) fn git_diff_view(&self, path: &Path, staged: bool, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let id = SharedString::from(format!("git-diff-{staged}-{}", path.display()));
        let body = match self.git_diffs.get(&(path.to_owned(), staged)) {
            Some(Ok(git::Diff::Text { old, new })) => self.diff_pane(id, super::panes::LineSource::GitDiff(path.to_owned(), staged), old, new, window, cx),
            Some(Ok(git::Diff::Image { old, new })) => super::media::image_diff(colors, old.as_ref(), new.as_ref(), self.settings.image_diff_stacked),
            Some(Ok(git::Diff::Binary)) => empty(colors, Glyph::FileDiff, "Binary file", "Its change can't be shown as text.").into_any_element(),
            Some(Ok(git::Diff::Large)) => empty(colors, Glyph::FileDiff, "Large file", "This file is too large to diff here.").into_any_element(),
            Some(Ok(git::Diff::Conflict { text })) => self.conflict_view(path, text.as_deref(), cx),
            Some(Err(error)) => empty(colors, Glyph::FileDiff, "No diff", error.clone()).into_any_element(),
            None => label(colors, "Loading diff…").p_3().into_any_element(),
        };
        // What is left to settle in a conflicted file; `None` for an ordinary change.
        let conflict = match self.git_diffs.get(&(path.to_owned(), staged)) {
            Some(Ok(git::Diff::Conflict { text })) => {
                Some(text.as_deref().map(|t| git::conflict_pieces(t).iter().filter(|p| matches!(p, git::ConflictPiece::Block(_))).count()))
            }
            _ => None,
        };
        let busy = self.git_busy;
        let settle = |id: &'static str, text: &'static str, tip: &'static str, side: Option<git::Side>, cx: &mut Context<Self>| {
            let path = path.to_owned();
            Button::new(id).label(text).ghost().xsmall().disabled(busy).tooltip(tip).on_click(cx.listener(move |s, _, _, cx| s.settle_file(&path, side, cx)))
        };
        let image = matches!(self.git_diffs.get(&(path.to_owned(), staged)), Some(Ok(git::Diff::Image { .. })));
        let stacked = self.settings.image_diff_stacked;
        let layout = |id: &'static str, glyph: Glyph, tip: &'static str, value: bool| {
            Button::new(id).icon(glyph).ghost().xsmall().selected(stacked == value).tooltip(tip).on_click(cx.listener(move |s, _, _, cx| {
                if s.settings.image_diff_stacked != value {
                    s.settings.image_diff_stacked = value;
                    let _ = s.settings.save();
                    cx.notify();
                }
            }))
        };
        let entry = self.git_snapshots.values().filter_map(|s| s.as_ref().ok()).find_map(|s| s.entries.iter().find(|e| s.root.join(&e.path) == path));
        col()
            .size_full()
            .child(
                row()
                    .flex_shrink_0()
                    .h(px(32.))
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(rgb(colors.row_border))
                    .child(label(colors, match conflict {
                        Some(Some(0)) => "Conflict · settled, not yet marked resolved".to_string(),
                        Some(Some(n)) => format!("Conflict · {n} to settle"),
                        Some(None) => "Conflict".to_string(),
                        None if staged => "Staged · HEAD → Index".to_string(),
                        None => "Unstaged · Index → Working tree".to_string(),
                    }))
                    .when_some(entry.filter(|_| conflict.is_none()).and_then(|e| e.stat(staged)), |s, (adds, dels)| s.child(stat(colors, adds, dels)))
                    .child(div().flex_1())
                    .when(image, |s| {
                        s.child(
                            row()
                                .gap(px(2.))
                                .child(layout("image-diff-beside", Glyph::Columns, "Side by side", false))
                                .child(layout("image-diff-stacked", Glyph::Rows, "Stacked", true)),
                        )
                    })
                    .when_some(conflict, |s, left| {
                        s.child(settle("conflict-keep-current", "Accept All Current", "Settle the whole file with what was checked out", Some(git::Side::Current), cx))
                            .child(settle("conflict-take-incoming", "Accept All Incoming", "Settle the whole file with what was being brought in", Some(git::Side::Incoming), cx))
                            .child(settle("conflict-mark-resolved", "Mark resolved", "Stage the file as it stands now", None, cx).map(|b| if left == Some(0) { b.primary() } else { b }))
                    })
                    .child(
                        Button::new("git-view-file").ghost().xsmall().label("Open file").on_click(cx.listener({
                            let path = path.to_owned();
                            move |s, _, _, cx| s.open(TabKind::File(path.clone()), cx)
                        })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::tidy_commit_message;

    #[test]
    fn commit_messages_lose_their_fences() {
        assert_eq!(tidy_commit_message("  feat: add x\n").as_deref(), Some("feat: add x"));
        assert_eq!(tidy_commit_message("```text\nfix(git): y\n\nbody\n```").as_deref(), Some("fix(git): y\n\nbody"));
        assert_eq!(tidy_commit_message("`chore: z`").as_deref(), Some("chore: z"));
        assert_eq!(tidy_commit_message(" \n"), None);
    }
}
