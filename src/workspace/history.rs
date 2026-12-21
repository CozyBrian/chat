//! The commit graph, after Gitflow's: every branch's history beside its lanes,
//! and below it a commit's message, the files it changed and their diffs. Also
//! the card that opens over a line's blame, whose hash leads here.
use super::panes::{LineSource, pane_header};
use super::ui::*;
use super::*;
use crate::{
    git::{self, RefKind},
    graph::{self, paint},
    icons::Glyph,
};
use crate::menu::{Entry, Item};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    input::Input,
    resizable::{h_resizable, resizable_panel, v_resizable},
};
use std::sync::Arc;

const ROW: f32 = 28.;
const GRAPH_MAX: f32 = 260.;
const GRAPH_MIN: f32 = 58.;
/// How long the pointer rests on a blame note before its card opens.
const BLAME_DELAY: Duration = Duration::from_millis(300);
/// The anchor the branch list opens at.
const BRANCH_MENU: &str = "history-branch";

/// A repository's history as read, laid out as a graph.
pub(super) struct Log {
    pub commits: Vec<git::LogCommit>,
    pub graph: graph::Graph,
    index: HashMap<String, usize>,
}
impl Log {
    fn new(commits: Vec<git::LogCommit>) -> Self {
        let graph = graph::layout(commits.iter().map(|c| (c.sha.as_str(), c.parents.as_slice())));
        let index = commits.iter().enumerate().map(|(i, c)| (c.sha.clone(), i)).collect();
        Self { commits, graph, index }
    }
}

/// One repository's commit graph tab.
pub(super) struct History {
    /// `None` until first read.
    pub(super) log: Option<Result<Arc<Log>, String>>,
    /// Where the refs pointed and which branch was shown when last read, so
    /// a refresh that moved nothing reads nothing.
    tips: Option<(String, Option<String>)>,
    /// The one branch shown, or every branch.
    branch: Option<String>,
    /// Every branch there is to pick from, as last read.
    pub(super) branches: Vec<String>,
    pub(super) fetching: bool,
    reading: bool,
    /// Read again once the read under way lands.
    again: bool,
    /// The commit whose detail shows, and the file of it whose diff shows.
    pub(super) selected: Option<String>,
    pub(super) file: Option<PathBuf>,
    /// Scroll the selected commit into view once the log is there.
    reveal: bool,
    scroll: UniformListScrollHandle,
    /// Each commit's detail once read; absent while reading.
    details: HashMap<String, Result<Arc<git::CommitDetail>, String>>,
    pub(super) diffs: HashMap<(String, PathBuf), Result<git::Diff, String>>,
}
impl History {
    fn new() -> Self {
        Self {
            log: None,
            tips: None,
            branch: None,
            branches: Vec::new(),
            fetching: false,
            reading: false,
            again: false,
            selected: None,
            file: None,
            reveal: false,
            scroll: UniformListScrollHandle::new(),
            details: HashMap::new(),
            diffs: HashMap::new(),
        }
    }
}

/// The card over a blame note: the commit that last changed the line.
#[derive(Default)]
pub(super) struct BlameCards {
    pub(super) card: Option<BlameCard>,
    /// The pointer is over the card, which keeps it open.
    in_card: bool,
    /// Counts each note hovered and each closing, so a timer can tell it's stale.
    seq: u64,
    closing: Option<u64>,
}
pub(super) struct BlameCard {
    commit: git::Commit,
    /// The repository the line's file is in, where its hash leads.
    root: Option<PathBuf>,
    point: Point<Pixels>,
    /// Shown once the pointer has rested on the note.
    pub(super) shown: bool,
    seq: u64,
}

/// What a blame note needs to open its card.
#[derive(Clone)]
pub(super) struct BlameHover {
    pub this: WeakEntity<Workspace>,
    pub path: PathBuf,
}

/// Pictures of commit authors, fetched once each and kept for the session.
/// Only authors whose address is GitHub's private one name their account, so
/// only theirs are asked for; everyone else gets their initials.
#[derive(Default)]
pub(super) struct Avatars {
    /// `None` while fetching, or when there is none.
    images: RefCell<HashMap<String, Option<Arc<Image>>>>,
}

/// The GitHub account a commit address belongs to: `123+login@` or `login@`
/// at `users.noreply.github.com`.
fn github_login(email: &str) -> Option<&str> {
    let local = email.strip_suffix("@users.noreply.github.com")?;
    let login = local.split_once('+').map_or(local, |(_, login)| login);
    (!login.is_empty() && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then_some(login)
}

/// An image's format from its first bytes.
fn image_format(bytes: &[u8]) -> Option<ImageFormat> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [0xFF, 0xD8, ..] => Some(ImageFormat::Jpeg),
        [b'G', b'I', b'F', ..] => Some(ImageFormat::Gif),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(ImageFormat::Webp),
        _ => None,
    }
}

/// Up to two letters for a name: its first and last words' first letters.
fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| w.chars().next().is_some_and(char::is_alphanumeric)).collect();
    let first = |w: &str| w.chars().next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    match words.as_slice() {
        [] => "?".into(),
        [one] => first(one),
        [a, .., b] => first(a) + &first(b),
    }
}

fn name_hash(name: &str) -> usize {
    name.bytes().fold(5381usize, |h, b| h.wrapping_mul(33) ^ b as usize)
}

/// Whether a commit answers a search: by subject, author, ref, or a hash's start.
fn matches(c: &git::LogCommit, query: &str) -> bool {
    c.subject.to_lowercase().contains(query)
        || c.author.to_lowercase().contains(query)
        || c.email.to_lowercase().contains(query)
        || c.sha.starts_with(query)
        || c.refs.iter().any(|r| r.name.to_lowercase().contains(query))
}

fn ref_colors(colors: Palette, kind: RefKind) -> (u32, u32) {
    match kind {
        RefKind::Head => (colors.green, colors.green_tint),
        RefKind::Branch => (colors.blue, colors.blue_tint),
        RefKind::Remote => (colors.muted, colors.hover),
        RefKind::Tag => (colors.amber, colors.amber_tint),
    }
}

pub(super) fn short(sha: &str) -> String {
    sha.chars().take(7).collect()
}

fn date(time: i64) -> String {
    chrono::DateTime::from_timestamp(time, 0).map(|d| d.with_timezone(&chrono::Local).format("%b %-d, %Y").to_string()).unwrap_or_default()
}

/// A file's status letter in its colour.
fn status_mark(colors: Palette, status: u8) -> Div {
    let (letter, color) = match status {
        b'A' => ("A", colors.green),
        b'D' => ("D", colors.red),
        b'R' => ("R", colors.blue),
        b'C' => ("C", colors.blue),
        b'T' => ("T", colors.amber),
        _ => ("M", colors.amber),
    };
    div().w(px(12.)).flex_shrink_0().mono_font().text_size(px(crate::theme::scaled_ui(11.))).font_weight(FontWeight::SEMIBOLD).text_color(rgb(color)).child(letter)
}

impl Workspace {
    /// The repository a file is in, among those the Git panel has read.
    pub(super) fn repo_root_of(&self, path: &Path) -> Option<PathBuf> {
        self.git_snapshots.values().filter_map(|s| s.as_ref().ok()).filter(|s| path.starts_with(&s.root)).max_by_key(|s| s.root.as_os_str().len()).map(|s| s.root.clone())
    }

    /// Open the commit graph of the repository at `root`.
    pub(super) fn open_history(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.histories.entry(root.clone()).or_insert_with(History::new);
        self.read_history(root.clone(), cx);
        self.open(TabKind::Commits(root), cx);
    }

    /// Open the commit graph at commit `sha`, with its detail.
    pub(super) fn show_commit(&mut self, root: PathBuf, sha: String, cx: &mut Context<Self>) {
        self.open_history(root.clone(), cx);
        self.select_commit(&root, Some(sha), true, cx);
    }

    /// Read history again where the graph is open, now that Git may have moved.
    pub(super) fn refresh_histories(&mut self, cx: &mut Context<Self>) {
        let open: Vec<PathBuf> = self.tabs.iter().filter_map(|t| if let TabKind::Commits(root) = &t.kind { Some(root.clone()) } else { None }).collect();
        for root in open {
            self.read_history(root, cx);
        }
    }

    fn read_history(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some(history) = self.histories.get_mut(&root) else { return };
        if history.reading {
            history.again = true;
            return;
        }
        history.reading = true;
        let known = history.tips.clone().filter(|_| matches!(history.log, Some(Ok(_))));
        let branch = history.branch.clone();
        let at = root.clone();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move {
                    let tips = (git::tips(&at), branch.clone());
                    if known.as_ref() == Some(&tips) {
                        return (tips, None);
                    }
                    let log = git::log(&at, git::LOG_LIMIT, branch.as_deref()).map(|commits| Arc::new(Log::new(commits)));
                    (tips, Some((log, git::branches(&at).unwrap_or_default())))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(history) = s.histories.get_mut(&root) else { return };
                history.reading = false;
                let (tips, log) = read;
                history.tips = Some(tips);
                if let Some((log, branches)) = log {
                    history.branches = branches;
                    history.log = Some(log);
                    // A commit amended or undone away has no detail to show.
                    if let (Some(Ok(log)), Some(sha)) = (&history.log, &history.selected)
                        && !log.index.contains_key(sha)
                        && !history.details.contains_key(sha)
                    {
                        history.selected = None;
                    }
                    s.reveal_commit(&root);
                    cx.notify();
                }
                if std::mem::take(&mut s.histories.get_mut(&root).expect("read above").again) {
                    s.read_history(root, cx);
                }
            });
        })
        .detach();
    }

    /// Show one branch's history, or every branch's.
    pub(super) fn pick_branch(&mut self, root: &Path, branch: Option<String>, cx: &mut Context<Self>) {
        let Some(history) = self.histories.get_mut(root) else { return };
        if history.branch == branch {
            return;
        }
        history.branch = branch;
        history.reveal = history.selected.is_some();
        self.read_history(root.to_path_buf(), cx);
        cx.notify();
    }

    /// Fetch every remote, then read history again.
    pub(super) fn fetch_history(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(history) = self.histories.get_mut(root).filter(|h| !h.fetching) else { return };
        history.fetching = true;
        cx.notify();
        let (at, root) = (root.to_path_buf(), root.to_path_buf());
        cx.spawn(async move |this, cx| {
            let fetched = cx.background_executor().spawn(async move { git::fetch(&at) }).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(history) = s.histories.get_mut(&root) {
                    history.fetching = false;
                }
                if let Err(error) = fetched {
                    s.git_failed(root.clone(), "Fetch", error, cx);
                }
                // The branch list and its ahead count move too.
                s.refresh_git(cx);
                s.read_history(root, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// The search's query, as matched.
    fn history_query(&self, cx: &App) -> String {
        self.history_search.read(cx).value().trim().to_lowercase()
    }

    /// Enter in the search: select the next commit it matches below the
    /// selected one, or above with shift, wrapping around.
    pub(super) fn next_commit_match(&mut self, back: bool, cx: &mut Context<Self>) {
        let query = self.history_query(cx);
        let Some(TabKind::Commits(root)) = self.tabs.get(self.active).map(|t| t.kind.clone()) else { return };
        let Some(history) = self.histories.get(&root) else { return };
        let Some(Ok(log)) = &history.log else { return };
        if query.is_empty() || log.commits.is_empty() {
            return;
        }
        let n = log.commits.len();
        let from = history.selected.as_ref().and_then(|s| log.index.get(s).copied());
        let order: Vec<usize> = match (from, back) {
            (Some(i), false) => (1..=n).map(|k| (i + k) % n).collect(),
            (Some(i), true) => (1..=n).map(|k| (i + n - k) % n).collect(),
            (None, false) => (0..n).collect(),
            (None, true) => (0..n).rev().collect(),
        };
        if let Some(found) = order.into_iter().find(|&i| matches(&log.commits[i], &query)) {
            let sha = log.commits[found].sha.clone();
            self.select_commit(&root, Some(sha), true, cx);
        }
    }

    /// An author's picture, or their initials on their colour until it comes
    /// (or when GitHub has none).
    fn avatar(&self, name: &str, email: &str, size: f32, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        if let Some(login) = github_login(email) {
            let known = self.avatars.images.borrow().get(login).cloned();
            match known {
                Some(Some(image)) => return img(ImageSource::Image(image)).size(px(size)).flex_shrink_0().rounded_full().into_any_element(),
                Some(None) => {}
                None => self.fetch_avatar(login.to_owned(), cx),
            }
        }
        let hue = colors.lanes[name_hash(name) % colors.lanes.len()];
        div()
            .size(px(size))
            .flex_shrink_0()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(rgb(hue)).opacity(0.18))
            .text_color(rgb(hue))
            .text_size(px((size * 0.42).max(8.)))
            .font_weight(FontWeight::SEMIBOLD)
            .child(initials(name))
            .into_any_element()
    }

    fn fetch_avatar(&self, login: String, cx: &mut Context<Self>) {
        self.avatars.images.borrow_mut().insert(login.clone(), None);
        cx.spawn(async move |this, cx| {
            let url = format!("https://avatars.githubusercontent.com/{login}?s=64");
            let image = cx
                .background_executor()
                .spawn(async move {
                    let out = std::process::Command::new("curl").args(["-fsSL", "--max-time", "15", "--max-filesize", "2000000", &url]).output().ok()?;
                    let bytes = out.status.success().then_some(out.stdout)?;
                    image_format(&bytes).map(|f| Arc::new(Image::from_bytes(f, bytes)))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if image.is_some() {
                    s.avatars.images.borrow_mut().insert(login, image);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Scroll the selected commit into view, when asked to and it's listed.
    fn reveal_commit(&mut self, root: &Path) {
        let Some(history) = self.histories.get_mut(root) else { return };
        let (Some(Ok(log)), Some(sha)) = (&history.log, &history.selected) else { return };
        if !history.reveal {
            return;
        }
        if let Some(&i) = log.index.get(sha) {
            history.scroll.scroll_to_item(i, ScrollStrategy::Center);
        }
        history.reveal = false;
    }

    /// Show `sha`'s detail, or none; `reveal` scrolls the list to it.
    fn select_commit(&mut self, root: &Path, sha: Option<String>, reveal: bool, cx: &mut Context<Self>) {
        let Some(history) = self.histories.get_mut(root) else { return };
        if history.selected != sha {
            history.file = None;
        }
        history.selected = sha.clone();
        history.reveal = reveal;
        self.reveal_commit(root);
        if let Some(sha) = sha {
            self.read_commit(root.to_path_buf(), sha, cx);
        }
        cx.notify();
    }

    fn read_commit(&mut self, root: PathBuf, sha: String, cx: &mut Context<Self>) {
        let Some(history) = self.histories.get_mut(&root) else { return };
        if let Some(Ok(detail)) = history.details.get(&sha) {
            // Read already: show its first file, if none is picked.
            if history.file.is_none()
                && let Some(first) = detail.files.first()
            {
                let path = first.path.clone();
                self.select_commit_file(&root, &sha, path, cx);
            }
            return;
        }
        if history.details.contains_key(&sha) {
            return;
        }
        let at = root.clone();
        let asked = sha.clone();
        cx.spawn(async move |this, cx| {
            let detail = cx.background_executor().spawn(async move { git::commit_detail(&at, &asked).map(Arc::new) }).await;
            let _ = this.update(cx, |s, cx| {
                let Some(history) = s.histories.get_mut(&root) else { return };
                history.details.insert(sha.clone(), detail);
                if history.selected.as_ref() == Some(&sha) {
                    s.read_commit(root, sha, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_commit_file(&mut self, root: &Path, sha: &str, path: PathBuf, cx: &mut Context<Self>) {
        let Some(history) = self.histories.get_mut(root) else { return };
        history.file = Some(path.clone());
        cx.notify();
        self.read_commit_diff(root, sha, path, cx);
    }

    /// Open a commit's change to one file in a tab of its own.
    pub(super) fn open_commit_diff(&mut self, root: PathBuf, sha: String, path: PathBuf, cx: &mut Context<Self>) {
        self.read_commit_diff(&root, &sha, path.clone(), cx);
        self.open(TabKind::CommitDiff(root, sha, path), cx);
    }

    /// Read a commit's change to one file, unless it's been read.
    fn read_commit_diff(&mut self, root: &Path, sha: &str, path: PathBuf, cx: &mut Context<Self>) {
        let Some(history) = self.histories.get_mut(root) else { return };
        let key = (sha.to_owned(), path.clone());
        if history.diffs.contains_key(&key) {
            return;
        }
        let Some(Ok(detail)) = history.details.get(sha).cloned() else { return };
        let Some(file) = detail.files.iter().find(|f| f.path == path).cloned() else { return };
        let at = root.to_path_buf();
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let diff = cx.background_executor().spawn(async move { git::commit_diff(&at, &detail.sha, detail.parents.first().map(String::as_str), &file) }).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(history) = s.histories.get_mut(&root) {
                    history.diffs.insert(key, diff);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ── The tab ──────────────────────────────────────────────────────────────

    pub(super) fn history_view(&self, root: &Path, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(history) = self.histories.get(root) else {
            return empty(colors, Glyph::Graph, "Commits", "Open the commit graph from the Git panel.").into_any_element();
        };
        let query = self.history_query(cx);
        let count = match &history.log {
            Some(Ok(log)) if query.is_empty() => {
                let n = log.commits.len();
                let more = if n >= git::LOG_LIMIT { "+" } else { "" };
                Some(format!("{n}{more} commit{}", if n == 1 { "" } else { "s" }))
            }
            Some(Ok(log)) => Some(format!("{} matching", log.commits.iter().filter(|c| matches(c, &query)).count())),
            _ => None,
        };
        let header = row()
            .h(px(36.))
            .flex_shrink_0()
            .px_2()
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .child(self.branch_picker(root, history, cx))
            .child(divider(colors))
            .child(
                div().w(px(260.)).child(
                    Input::new(&self.history_search)
                        .small()
                        .appearance(false)
                        .prefix(icon(IconName::Search).text_color(rgb(colors.muted)))
                        .cleanable(true),
                ),
            )
            .when_some(count, |s, text| s.child(label(colors, text)))
            .child(div().flex_1())
            .when(history.reading, |s| s.child(spinner(colors)))
            .child(
                Button::new("history-fetch")
                    .label("Fetch")
                    .icon(IconName::ArrowDown)
                    .outline()
                    .xsmall()
                    .loading(history.fetching)
                    .disabled(history.fetching)
                    .tooltip("git fetch --all --prune --tags")
                    .on_click(cx.listener({
                        let root = root.to_path_buf();
                        move |s, _, _, cx| s.fetch_history(&root, cx)
                    })),
            )
            .child(icon_button("history-refresh", Glyph::RotateCcw, "Read history again").ghost().xsmall().on_click(cx.listener({
                let root = root.to_path_buf();
                move |s, _, _, cx| {
                    if let Some(h) = s.histories.get_mut(&root) {
                        h.tips = None;
                    }
                    s.read_history(root.clone(), cx);
                }
            })));
        let list = match &history.log {
            None => label(colors, "Reading history…").p_3().into_any_element(),
            Some(Err(error)) => empty(colors, Glyph::Graph, "Couldn't read history", error.clone()).into_any_element(),
            Some(Ok(log)) if log.commits.is_empty() => empty(colors, Glyph::Commit, "No commits", "This repository has no history yet.").into_any_element(),
            Some(Ok(log)) => self.history_list(root, history, log.clone(), query, cx),
        };
        let body = match history.selected.clone() {
            Some(sha) => v_resizable(SharedString::from(format!("commit-split-{}", root.display())))
                .child(resizable_panel().size_range(px(120.)..Pixels::MAX).child(list))
                .child(resizable_panel().size(px(420.)).size_range(px(160.)..px(1600.)).child(self.commit_detail_view(root, history, &sha, window, cx)))
                .into_any_element(),
            None => list,
        };
        col().size_full().bg(rgb(colors.background)).child(header).child(div().flex_1().min_h_0().child(body)).into_any_element()
    }

    /// Which history shows: every branch's, or one picked from the list.
    fn branch_picker(&self, root: &Path, history: &History, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let trigger = row()
            .id(BRANCH_MENU)
            .debug_selector(|| BRANCH_MENU.into())
            .h(px(24.))
            .max_w(px(240.))
            .px(px(8.))
            .gap(px(6.))
            .rounded(px(5.))
            .cursor_pointer()
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.text))
            .hover(|s| s.bg(rgb(colors.hover)))
            .child(icon(if history.branch.is_some() { Glyph::Branch } else { Glyph::Graph }).size(px(13.)).text_color(rgb(colors.muted)))
            .child(div().min_w_0().truncate().child(history.branch.clone().unwrap_or_else(|| "All branches".into())))
            .child(icon(IconName::ChevronDown).size(px(12.)).text_color(rgb(colors.muted)));
        let root = root.to_path_buf();
        self.popover_trigger(BRANCH_MENU, trigger, Anchor::TopLeft, 300., Some("Find a branch…"), move |s, weak, _| {
            let Some(history) = s.histories.get(&root) else { return vec![] };
            let pick = |branch: Option<String>| {
                let (weak, root) = (weak.clone(), root.clone());
                move |_: &mut Window, cx: &mut App| {
                    let _ = weak.update(cx, |s, cx| s.pick_branch(&root, branch.clone(), cx));
                }
            };
            let mut out = vec![Entry::Item(Item::new("All branches").icon(Glyph::Graph).checked(history.branch.is_none()).on_click(pick(None)))];
            if !history.branches.is_empty() {
                out.push(Entry::Separator);
                out.push(Entry::Label("Branches".into()));
                for b in &history.branches {
                    out.push(Entry::Item(Item::new(b.clone()).icon(Glyph::Branch).checked(history.branch.as_ref() == Some(b)).on_click(pick(Some(b.clone())))));
                }
            }
            out
        }, cx)
    }

    fn history_list(&self, root: &Path, history: &History, log: Arc<Log>, query: String, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let graph_w = paint::width(log.graph.lanes).clamp(GRAPH_MIN, GRAPH_MAX);
        let selected = history.selected.clone();
        let header = row()
            .h(px(24.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .text_size(px(crate::theme::scaled_ui(11.5)))
            .text_color(rgb(colors.muted))
            .child(div().w(px(graph_w)).flex_shrink_0().pl_3().child("Graph"))
            .child(div().flex_1().px_2().child("Description"))
            .child(div().w(px(150.)).flex_shrink_0().px_2().child("Author"))
            .child(div().w(px(76.)).flex_shrink_0().px_2().child("Commit"))
            .child(div().w(px(100.)).flex_shrink_0().px_2().child("Date"));
        let root = root.to_path_buf();
        let now = chrono::Utc::now().timestamp();
        let list = uniform_list(
            SharedString::from(format!("history-{}", root.display())),
            log.commits.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                let colors = palette(cx);
                range
                    .map(|i| {
                        let c = &log.commits[i];
                        let graph_row = log.graph.rows[i].clone();
                        let head = c.refs.iter().any(|r| r.kind == RefKind::Head);
                        let is_selected = selected.as_deref() == Some(c.sha.as_str());
                        let dim = !query.is_empty() && !matches(c, &query);
                        let bg = if is_selected { colors.selected } else { colors.background };
                        let lanes = colors.lanes;
                        let graph = canvas(|_, _, _| {}, move |bounds, _, window, _| paint::row(&graph_row, bounds, &|c| lanes[c % lanes.len()], bg, head, window)).size_full();
                        let refs = c.refs.iter().take(4).map(|r| {
                            let (fg, bg) = ref_colors(colors, r.kind);
                            row()
                                .flex_shrink_0()
                                .max_w(px(200.))
                                .h(px(18.))
                                .px(px(5.))
                                .gap(px(3.))
                                .rounded(px(4.))
                                .bg(rgb(bg))
                                .text_color(rgb(fg))
                                .text_size(px(crate::theme::scaled_ui(11.)))
                                .font_weight(FontWeight::MEDIUM)
                                .when(r.kind == RefKind::Tag, |s| s.child(icon(Glyph::Tag).size(px(10.))))
                                .when(r.kind == RefKind::Head, |s| s.child(icon(IconName::Check).size(px(10.))))
                                .child(div().truncate().child(r.name.clone()))
                        });
                        let (root, sha) = (root.clone(), c.sha.clone());
                        row()
                            .id(("commit", i))
                            .debug_selector(move || format!("commit-row:{i}"))
                            .h(px(ROW))
                            .w_full()
                            .cursor_pointer()
                            .text_size(px(crate::theme::scaled_ui(12.5)))
                            .when(is_selected, |s| s.bg(rgb(colors.selected)))
                            .when(!is_selected, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                            .child(div().w(px(graph_w)).h_full().flex_shrink_0().overflow_hidden().child(graph))
                            .child(row().flex_1().min_w_0().px_2().gap(px(6.)).when(dim, |s| s.opacity(0.3)).children(refs).child(div().min_w_0().truncate().text_color(rgb(colors.text)).child(c.subject.clone())))
                            .child(
                                row()
                                    .w(px(150.))
                                    .flex_shrink_0()
                                    .px_2()
                                    .gap(px(6.))
                                    .when(dim, |s| s.opacity(0.3))
                                    .child(s.avatar(&c.author, &c.email, 16., cx))
                                    .child(div().min_w_0().truncate().text_color(rgb(colors.muted)).child(c.author.clone())),
                            )
                            .child(div().w(px(76.)).flex_shrink_0().px_2().when(dim, |s| s.opacity(0.3)).mono_font().text_size(px(crate::theme::scaled_ui(11.5))).text_color(rgb(colors.muted)).child(short(&c.sha)))
                            .child(div().w(px(100.)).flex_shrink_0().px_2().when(dim, |s| s.opacity(0.3)).truncate().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted)).child(super::panes::ago(now - c.time)))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                let again = s.histories.get(&root).is_some_and(|h| h.selected.as_ref() == Some(&sha));
                                s.select_commit(&root, (!again).then(|| sha.clone()), false, cx);
                            }))
                    })
                    .collect()
            }),
        )
        .track_scroll(&history.scroll.clone())
        .map(own_axis)
        .size_full();
        col().size_full().child(header).child(div().flex_1().min_h_0().child(list)).into_any_element()
    }

    /// A hash that copies itself on a click.
    fn sha_chip(&self, id: impl Into<ElementId>, sha: &str, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = palette(cx);
        let full = sha.to_owned();
        div()
            .id(id)
            .px(px(5.))
            .h(px(18.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .bg(rgb(colors.chrome))
            .border_1()
            .border_color(rgb(colors.border))
            .mono_font()
            .text_size(px(crate::theme::scaled_ui(11.)))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(colors.text)))
            .child(short(sha))
            .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Copy full hash").build(w, cx))
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(full.clone())))
    }

    fn commit_detail_view(&self, root: &Path, history: &History, sha: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let listed = match &history.log {
            Some(Ok(log)) => log.index.get(sha).map(|&i| log.commits[i].clone()),
            _ => None,
        };
        let detail = history.details.get(sha);
        let info = detail.and_then(|d| d.as_ref().ok()).cloned();
        let title = info.as_ref().map(|d| d.subject().to_owned()).or_else(|| listed.as_ref().map(|c| c.subject.clone())).unwrap_or_default();
        let rest = info.as_ref().map(|d| d.body().to_owned()).unwrap_or_default();
        let author = info.as_ref().map(|d| (d.author.clone(), d.email.clone(), d.time)).or_else(|| listed.as_ref().map(|c| (c.author.clone(), c.email.clone(), c.time)));
        let parents = info.as_ref().map(|d| d.parents.clone()).or_else(|| listed.as_ref().map(|c| c.parents.clone())).unwrap_or_default();
        let now = chrono::Utc::now().timestamp();
        let close = {
            let root = root.to_path_buf();
            icon_button("close-commit", IconName::Close, "Close").ghost().xsmall().on_click(cx.listener(move |s, _, _, cx| s.select_commit(&root, None, false, cx)))
        };
        let head = col()
            .flex_shrink_0()
            .px_3()
            .pt_2()
            .pb_2()
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .child(
                row()
                    .gap_2()
                    .child(icon(Glyph::Commit).size(px(14.)).text_color(rgb(colors.muted)))
                    .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(self.sha_chip("commit-detail-sha", sha, cx))
                    .child(close),
            )
            .when_some(author, |s, (who, email, time)| {
                s.child(
                    row()
                        .gap_2()
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child(self.avatar(&who, &email, 16., cx))
                        .child(div().text_color(rgb(colors.text)).child(who))
                        .child(format!("committed {} · {}", super::panes::ago(now - time), date(time)))
                        .when(!parents.is_empty(), |s| s.child(div().text_color(rgb(colors.quiet)).child("·")).child(if parents.len() > 1 { "parents" } else { "parent" }))
                        .children(parents.iter().map(|p| {
                            let (root, p) = (root.to_path_buf(), p.clone());
                            div()
                                .id(SharedString::from(format!("parent-{p}")))
                                .mono_font()
                                .text_size(px(crate::theme::scaled_ui(11.5)))
                                .text_color(rgb(colors.blue))
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .child(short(&p))
                                .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Go to this parent").build(w, cx))
                                .on_click(cx.listener(move |s, _, _, cx| s.select_commit(&root, Some(p.clone()), true, cx)))
                        })),
                )
            })
            .when(!rest.is_empty(), |s| {
                s.child(
                    div()
                        .id("commit-message")
                        .max_h(px(120.))
                        .overflow_y_scroll().map(own_axis)
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .line_height(relative(1.5))
                        .text_color(rgb(colors.muted))
                        .whitespace_normal()
                        .child(rest),
                )
            });
        let body = match detail {
            Some(Ok(info)) if info.files.is_empty() => empty(colors, Glyph::FileDiff, "No changes", "This commit changed no files against its first parent.").into_any_element(),
            Some(Ok(info)) => h_resizable(SharedString::from(format!("commit-files-{}", root.display())))
                .child(resizable_panel().size(px(260.)).size_range(px(160.)..px(500.)).child(self.commit_files(root, history, info, cx)))
                .child(resizable_panel().child(self.commit_file_diff(root, history, info, window, cx)))
                .into_any_element(),
            Some(Err(error)) => empty(colors, Glyph::Commit, "Couldn't read this commit", error.clone()).into_any_element(),
            None => label(colors, "Loading changes…").p_3().into_any_element(),
        };
        col()
            .size_full()
            .bg(rgb(colors.background))
            .border_t_1()
            .border_color(rgb(colors.border))
            .child(head)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn commit_files(&self, root: &Path, history: &History, info: &Arc<git::CommitDetail>, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let (adds, dels) = info.files.iter().filter_map(|f| f.stat).fold((0, 0), |(a, d), (x, y)| (a + x, d + y));
        let rows = info.files.iter().enumerate().map(|(i, f)| {
            let picked = history.file.as_ref() == Some(&f.path);
            let shown = f.path.to_string_lossy().into_owned();
            let (name, dir) = split_path(&shown);
            let (root, sha, path) = (root.to_path_buf(), info.sha.clone(), f.path.clone());
            let tip = SharedString::from(match &f.old_path {
                Some(old) => format!("{} → {}", old.display(), f.path.display()),
                None => shown.clone(),
            });
            row()
                .id(("commit-file", i))
                .h(px(24.))
                .px_3()
                .gap(px(6.))
                .flex_shrink_0()
                .cursor_pointer()
                .text_size(px(crate::theme::scaled_ui(12.5)))
                .when(picked, |s| s.bg(rgb(colors.selected)))
                .when(!picked, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                .child(status_mark(colors, f.status))
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(div().flex_shrink_0().text_color(rgb(colors.text)).child(name.to_string()))
                        .when(!dir.is_empty(), |s| s.child(div().min_w_0().flex_shrink(1.).overflow_hidden().text_ellipsis().text_color(rgb(colors.quiet)).child(dir.to_string()))),
                )
                .when_some(f.stat, |s, (a, d)| s.child(stat(colors, a, d)))
                .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx))
                .on_click(cx.listener(move |s, _, _, cx| s.select_commit_file(&root, &sha, path.clone(), cx)))
        });
        col()
            .size_full()
            .border_r_1()
            .border_color(rgb(colors.row_border))
            .child(
                row()
                    .h(px(28.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .child(format!("{} file{}", info.files.len(), if info.files.len() == 1 { "" } else { "s" }))
                    .child(div().flex_1())
                    .child(stat(colors, adds, dels)),
            )
            .child(div().id("commit-files").flex_1().min_h_0().overflow_y_scroll().map(own_axis).child(col().pb_2().children(rows)))
            .into_any_element()
    }

    fn commit_file_diff(&self, root: &Path, history: &History, info: &Arc<git::CommitDetail>, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(file) = history.file.as_ref().and_then(|p| info.files.iter().find(|f| &f.path == p)) else {
            return empty(colors, Glyph::FileDiff, "No file picked", "Pick a file to see its change.").into_any_element();
        };
        let key = SharedString::from(format!("commit-diff-{}-{}", info.sha, file.path.display()));
        let body = self.commit_diff_body(key, root, &info.sha, &file.path, window, cx);
        let shown = file.path.to_string_lossy().into_owned();
        let (at, sha, rel) = (root.to_path_buf(), info.sha.clone(), file.path.clone());
        col()
            .size_full()
            .child(pane_header(
                colors,
                Glyph::FileDiff,
                &shown,
                row()
                    .gap_2()
                    .font_family(crate::theme::ui_font())
                    .when_some(file.stat, |s, (a, d)| s.child(stat(colors, a, d)))
                    .child(
                        Button::new("commit-open-diff")
                            .ghost()
                            .xsmall()
                            .label("Open diff")
                            .tooltip("Open this change in its own tab")
                            .on_click(cx.listener(move |s, _, _, cx| s.open_commit_diff(at.clone(), sha.clone(), rel.clone(), cx))),
                    )
                    .children(self.commit_open_file(root, &file.path, cx)),
            ))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// A commit's change to one file, as a diff pane or why there's none.
    fn commit_diff_body(&self, key: SharedString, root: &Path, sha: &str, path: &Path, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let source = LineSource::Commit(root.to_path_buf(), sha.to_owned(), path.to_path_buf());
        match self.histories.get(root).and_then(|h| h.diffs.get(&(sha.to_owned(), path.to_path_buf()))) {
            Some(Ok(git::Diff::Text { old, new })) => self.diff_pane(key, source, old, new, window, cx),
            Some(Ok(git::Diff::Image { old, new })) => super::media::image_diff(colors, old.as_ref(), new.as_ref(), self.settings.image_diff_stacked),
            Some(Ok(git::Diff::Binary | git::Diff::Conflict { .. })) => empty(colors, Glyph::FileDiff, "Binary file", "Its change can't be shown as text.").into_any_element(),
            Some(Ok(git::Diff::Large)) => empty(colors, Glyph::FileDiff, "Large file", "This file is too large to diff here.").into_any_element(),
            Some(Err(error)) => empty(colors, Glyph::FileDiff, "No diff", error.clone()).into_any_element(),
            None => label(colors, "Loading diff…").p_3().into_any_element(),
        }
    }

    /// "Open file" for a commit's file, while it's still in the working tree.
    fn commit_open_file(&self, root: &Path, path: &Path, cx: &mut Context<Self>) -> Option<Button> {
        let path = root.join(path);
        path.exists().then(|| Button::new("commit-open-file").ghost().xsmall().label("Open file").on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::File(path.clone()), cx))))
    }

    /// The tab a commit's change to one file opens in.
    pub(super) fn commit_diff_view(&self, root: &Path, sha: &str, path: &Path, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let detail = self.histories.get(root).and_then(|h| h.details.get(sha)).and_then(|d| d.as_ref().ok());
        let stat_of = detail.and_then(|d| d.files.iter().find(|f| f.path == path)).and_then(|f| f.stat);
        let subject = detail.map(|d| d.subject().to_owned()).unwrap_or_default();
        let key = SharedString::from(format!("commit-tab-diff-{sha}-{}", path.display()));
        let body = self.commit_diff_body(key, root, sha, path, window, cx);
        let (at, commit) = (root.to_path_buf(), sha.to_owned());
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
                    .child(
                        div()
                            .id("commit-diff-sha")
                            .debug_selector(|| "commit-diff-sha".into())
                            .flex_shrink_0()
                            .mono_font()
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .text_color(rgb(colors.blue))
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .child(short(sha))
                            .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Show in the commit graph").build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| s.show_commit(at.clone(), commit.clone(), cx))),
                    )
                    .child(label(colors, subject).min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap())
                    .when_some(stat_of, |s, (a, d)| s.child(stat(colors, a, d)))
                    .child(div().flex_1())
                    .children(self.commit_open_file(root, path, cx)),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    // ── The blame card ───────────────────────────────────────────────────────

    /// The pointer came onto a blame note: open its card once it rests there.
    pub(super) fn blame_hovered(&mut self, commit: git::Commit, path: &Path, point: Point<Pixels>, cx: &mut Context<Self>) {
        let cards = &mut self.blame_cards;
        cards.closing = None;
        // Back on the note whose card is up.
        if cards.card.as_ref().is_some_and(|c| c.shown && c.commit.sha == commit.sha) {
            return;
        }
        cards.seq += 1;
        let seq = cards.seq;
        let root = self.repo_root_of(path);
        self.blame_cards.card = Some(BlameCard { commit, root, point, shown: false, seq });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BLAME_DELAY).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(card) = s.blame_cards.card.as_mut().filter(|c| c.seq == seq) {
                    card.shown = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The pointer left a blame note, or its card: let the card go after a
    /// moment, unless the pointer crosses to it or comes back.
    pub(super) fn blame_left(&mut self, cx: &mut Context<Self>) {
        let cards = &mut self.blame_cards;
        if cards.in_card || cards.card.is_none() {
            return;
        }
        if !cards.card.as_ref().is_some_and(|c| c.shown) {
            cards.card = None;
            return;
        }
        cards.seq += 1;
        let seq = cards.seq;
        cards.closing = Some(seq);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(super::lsp::CARD_GRACE).await;
            let _ = this.update(cx, |s, cx| {
                if s.blame_cards.closing == Some(seq) {
                    s.close_blame_card(cx);
                }
            });
        })
        .detach();
    }

    fn close_blame_card(&mut self, cx: &mut Context<Self>) {
        let cards = &mut self.blame_cards;
        cards.closing = None;
        cards.in_card = false;
        if cards.card.take().is_some() {
            cx.notify();
        }
    }

    fn blame_card_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.blame_cards.in_card = hovered;
        if hovered {
            self.blame_cards.closing = None;
        } else {
            self.blame_left(cx);
        }
    }

    /// The blame card, floating over everything.
    pub(super) fn blame_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let card = self.blame_cards.card.as_ref().filter(|c| c.shown)?;
        let commit = &card.commit;
        let now = chrono::Utc::now().timestamp();
        let body = if commit.committed() {
            let hash = div()
                .id("blame-card-sha")
                .debug_selector(|| "blame-card-sha".into())
                .mono_font()
                .text_size(px(crate::theme::scaled_ui(12.)))
                .text_color(rgb(colors.blue))
                .child(short(&commit.sha))
                .when_some(card.root.clone(), |s, root| {
                    let sha = commit.sha.clone();
                    s.cursor_pointer()
                        .hover(|s| s.underline())
                        .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Show in the commit graph").build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.close_blame_card(cx);
                            s.show_commit(root.clone(), sha.clone(), cx);
                        }))
                });
            let full = commit.sha.clone();
            col()
                .gap(px(6.))
                .child(
                    row()
                        .gap_2()
                        .child(icon(Glyph::Commit).size(px(13.)).text_color(rgb(colors.muted)))
                        .child(hash)
                        .child(div().flex_1())
                        .child(
                            Button::new("blame-card-copy")
                                .icon(IconName::Copy)
                                .ghost()
                                .xsmall()
                                .tooltip("Copy full hash")
                                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(full.clone()))),
                        ),
                )
                .child(
                    row()
                        .gap(px(6.))
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child(div().text_color(rgb(colors.text)).font_weight(FontWeight::MEDIUM).child(commit.author.clone()))
                        .child(format!("{} · {}", date(commit.time), super::panes::ago(now - commit.time))),
                )
                .child(div().text_size(px(crate::theme::scaled_ui(12.5))).text_color(rgb(colors.text)).whitespace_normal().child(commit.summary.clone()))
        } else {
            col().child(div().text_size(px(crate::theme::scaled_ui(12.5))).text_color(rgb(colors.muted)).child("Not committed yet"))
        };
        let surface = div()
            .id(("blame-card", card.seq as usize))
            .debug_selector(|| "blame-card".into())
            .occlude()
            .w(px(340.))
            .px_3()
            .py_2()
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(8.))
            .shadow_lg()
            .font_family(crate::theme::ui_font())
            .on_hover(cx.listener(|s, hovered: &bool, _, cx| s.blame_card_hovered(*hovered, cx)))
            .child(body);
        Some(
            deferred(anchored().position(card.point + point(px(-12.), px(14.))).snap_to_window_with_margin(px(8.)).child(surface))
                .with_priority(1)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{github_login, initials, matches};

    #[test]
    fn finds_github_accounts_in_their_private_addresses() {
        assert_eq!(github_login("12345+octo-cat@users.noreply.github.com"), Some("octo-cat"));
        assert_eq!(github_login("octocat@users.noreply.github.com"), Some("octocat"));
        assert_eq!(github_login("someone@example.com"), None);
        assert_eq!(github_login("a/b@users.noreply.github.com"), None, "nothing that could reshape the URL");
    }

    #[test]
    fn initials_and_search() {
        assert_eq!(initials("Ada King Lovelace"), "AL");
        assert_eq!(initials("ada"), "A");
        assert_eq!(initials(""), "?");
        let c = crate::git::LogCommit {
            sha: "abc123".into(),
            parents: vec![],
            author: "Ada".into(),
            email: "ada@example.com".into(),
            time: 0,
            subject: "Fix the Engine".into(),
            refs: vec![crate::git::Ref { name: "main".into(), kind: crate::git::RefKind::Head }],
        };
        for q in ["engine", "ada", "abc", "main", "example.com"] {
            assert!(matches(&c, q), "{q}");
        }
        assert!(!matches(&c, "123"), "a hash matches from its start");
    }
}
