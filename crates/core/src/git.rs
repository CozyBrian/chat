//! Local Git operations. Paths come from NUL-delimited status, never shell text.
//! Workflow reference: Zed's git_ui/{git_panel,staged_diff,unstaged_diff}.rs.
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub original: Option<PathBuf>,
    pub index: u8,
    pub worktree: u8,
    /// Lines added and removed in the index (HEAD → index) and in the working
    /// tree (index → working tree); `None` for binaries or no change on that side.
    pub staged_stat: Option<(u32, u32)>,
    pub unstaged_stat: Option<(u32, u32)>,
    /// Set when the path is a submodule: what changed in it.
    pub submodule: Option<Submodule>,
}
/// A changed submodule, from status's `S<c><m><u>` field and the commits recorded for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Submodule {
    /// Files edited inside it, and files Git doesn't track there yet.
    pub modified: bool,
    pub untracked: bool,
    /// Commits its checkout has that the parent's `HEAD` doesn't record, and the reverse.
    pub ahead: usize,
    pub behind: usize,
    /// Whether its checkout is at another commit than the parent's index records:
    /// a pointer move left to stage.
    pub unstaged_commit: bool,
}
impl Submodule {
    /// What changed, as a row says it: "3 new commits · changes inside".
    pub fn summary(&self) -> String {
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let mut parts = Vec::new();
        match (self.ahead, self.behind) {
            (0, 0) => {}
            (a, 0) => parts.push(format!("{a} new commit{}", plural(a))),
            (0, b) => parts.push(format!("{b} commit{} back", plural(b))),
            (a, b) => parts.push(format!("{a} ahead, {b} behind")),
        }
        if self.modified {
            parts.push("changes inside".into());
        } else if self.untracked {
            parts.push("untracked files inside".into());
        }
        if parts.is_empty() { "pointer moved".into() } else { parts.join(" · ") }
    }
}
impl Entry {
    pub fn conflict(&self) -> bool {
        self.index == b'U'
            || self.worktree == b'U'
            || matches!((self.index, self.worktree), (b'A', b'A') | (b'D', b'D'))
    }
    pub fn untracked(&self) -> bool {
        self.index == b'?'
    }
    /// The file's change on one side: the index's letter, or the working tree's.
    pub fn status(&self, staged: bool) -> u8 {
        if self.conflict() {
            b'U'
        } else if self.untracked() {
            b'?'
        } else if staged {
            self.index
        } else {
            self.worktree
        }
    }
    pub fn stat(&self, staged: bool) -> Option<(u32, u32)> {
        if staged { self.staged_stat } else { self.unstaged_stat }
    }
    pub fn staged(&self) -> bool {
        !self.conflict() && !matches!(self.index, b' ' | b'?')
    }
    pub fn unstaged(&self) -> bool {
        self.conflict() || self.worktree != b' '
    }
    /// Whether staging this side does anything: a submodule with only edits
    /// inside has no new commit for the parent to record.
    pub fn can_stage(&self) -> bool {
        self.submodule.as_ref().is_none_or(|s| s.unstaged_commit)
    }
    /// A rename already recorded in the index has no old path left to add.
    pub fn stage_paths(&self) -> Vec<PathBuf> {
        if matches!(self.worktree, b'R' | b'C') {
            self.paths()
        } else {
            vec![self.path.clone()]
        }
    }
    /// Whether discarding this side sends the file to the Trash: Git keeps no
    /// copy of it to go back to (untracked, new since HEAD, or a copy or rename's new path).
    pub fn discard_trashes(&self, staged: bool) -> bool {
        let side = if staged { self.index } else { self.worktree };
        self.untracked() || matches!(side, b'R' | b'C') || (staged && self.index == b'A')
    }
    pub fn paths(&self) -> Vec<PathBuf> {
        self.original
            .iter()
            .cloned()
            .chain(std::iter::once(self.path.clone()))
            .collect()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub root: PathBuf,
    /// Where the repository keeps its index and refs: `.git`, or elsewhere for a worktree.
    pub git_dir: PathBuf,
    pub branch: String,
    pub entries: Vec<Entry>,
    /// The branch's upstream, if it tracks one, and how many commits it is ahead of it.
    pub upstream: Option<String>,
    pub ahead: usize,
    /// How many of the upstream's commits the branch lacks, as of the last fetch.
    pub behind: usize,
    /// A merge, rebase or the like Git stopped partway through.
    pub state: Option<InProgress>,
    /// The commit `HEAD` points at; `None` before the first commit.
    pub last_commit: Option<LastCommit>,
    /// Every checkout of the repository, the main one first.
    pub worktrees: Vec<Worktree>,
    /// Changes put aside with `git stash`, newest first.
    pub stashes: Vec<Stash>,
    /// Local branches, most recently committed to first.
    pub local_branches: Vec<String>,
    /// `HEAD` is at a commit rather than a branch: `branch` holds its short hash.
    pub detached: bool,
    /// Submodules checked out in this tree, by absolute path, in `.gitmodules` order.
    pub submodules: Vec<PathBuf>,
    /// When detached, the branches whose tip is `HEAD`, to check one out
    /// without moving: local ones, then remote ones with no local branch of the name.
    pub head_branches: Vec<String>,
    /// Remote-tracking branches (`origin/main`), by name.
    pub remote_branches: Vec<String>,
}
/// Something Git stopped partway through, to be settled and continued, or aborted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InProgress {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}
impl InProgress {
    /// As a banner says it: "Merging".
    pub fn doing(self) -> &'static str {
        match self {
            InProgress::Merge => "Merging",
            InProgress::Rebase => "Rebasing",
            InProgress::CherryPick => "Cherry-picking",
            InProgress::Revert => "Reverting",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            InProgress::Merge => "merge",
            InProgress::Rebase => "rebase",
            InProgress::CherryPick => "cherry-pick",
            InProgress::Revert => "revert",
        }
    }
}
/// What the files Git leaves in its folder say it is in the middle of.
fn in_progress(git_dir: &Path) -> Option<InProgress> {
    // A rebase replays by cherry-picking, so it is asked about first.
    if git_dir.join("rebase-merge").is_dir() || git_dir.join("rebase-apply").is_dir() {
        Some(InProgress::Rebase)
    } else if git_dir.join("MERGE_HEAD").exists() {
        Some(InProgress::Merge)
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        Some(InProgress::CherryPick)
    } else if git_dir.join("REVERT_HEAD").exists() {
        Some(InProgress::Revert)
    } else {
        None
    }
}
/// One side of a conflict: `Current` is what was checked out (above the
/// `=======`), `Incoming` what was being brought in (below it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Current,
    Incoming,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    /// Its place in the stash list: `stash@{index}`.
    pub index: usize,
    /// What it was saved as: the message given, or the commit it was made on.
    pub message: String,
    /// The branch it was made on, when Git recorded one.
    pub branch: Option<String>,
    /// How long ago, as Git says it: "2 hours ago".
    pub when: String,
}
/// `stash list` records: ref, reflog subject and age, separated by unit separators.
fn parse_stashes(bytes: &[u8]) -> Vec<Stash> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\x1f');
            let (spec, subject, when) = (parts.next()?, parts.next()?, parts.next().unwrap_or(""));
            let index = spec.strip_prefix("stash@{")?.strip_suffix('}')?.parse().ok()?;
            // "WIP on main: 1a2b3c4 subject" for a plain stash, "On main: message" for a named one.
            let (head, rest) = subject.split_once(": ").unwrap_or(("", subject));
            let branch = head.strip_prefix("WIP on ").or_else(|| head.strip_prefix("On ")).map(str::to_owned);
            let message = if head.starts_with("WIP on ") {
                // Drop the abbreviated hash in front of the commit's subject.
                rest.split_once(' ').map_or(rest, |(_, s)| s).to_owned()
            } else {
                rest.to_owned()
            };
            Some(Stash { index, message, branch, when: when.to_owned() })
        })
        .collect()
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// The branch checked out, or `None` when detached.
    pub branch: Option<String>,
}
/// `worktree list --porcelain`: a record per checkout, separated by blank lines.
fn parse_worktrees(bytes: &[u8]) -> Vec<Worktree> {
    let text = String::from_utf8_lossy(bytes);
    let mut out: Vec<Worktree> = Vec::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            out.push(Worktree { path: PathBuf::from(p), branch: None });
        } else if let (Some(b), Some(last)) = (line.strip_prefix("branch "), out.last_mut()) {
            last.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
        } else if line == "bare" {
            // A bare repository has nothing checked out to show.
            out.pop();
        }
    }
    out
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastCommit {
    /// The whole message, to put back in the commit box when the commit is undone.
    pub message: String,
    /// Whether it has a parent; undoing a root commit empties the branch instead.
    pub has_parent: bool,
    /// What it changed, renames as a removal and an addition; empty for a merge.
    pub files: Vec<CommitFile>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitFile {
    pub path: PathBuf,
    /// `A`, `M`, `D` or `T`, as against its parent.
    pub status: u8,
    pub stat: Option<(u32, u32)>,
}
/// The files `HEAD` changed against its parent, or against nothing for a root commit.
fn commit_files(root: &Path) -> Vec<CommitFile> {
    let tree = |format: &str| run(root, &["diff-tree", "--root", "-r", "--no-commit-id", "--no-renames", "--no-ext-diff", "-z", format, "HEAD"]);
    let Ok(names) = tree("--name-status") else { return Vec::new() };
    let stats = tree("--numstat").map(|out| parse_numstat(&out)).unwrap_or_default();
    let mut fields = names.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut files = Vec::new();
    while let (Some(status), Some(name)) = (fields.next(), fields.next()) {
        let path = path(name);
        let stat = stats.iter().find(|(p, _)| *p == path).and_then(|(_, stat)| *stat);
        files.push(CommitFile { path, status: status.first().copied().unwrap_or(b'M'), stat });
    }
    files
}
impl LastCommit {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
}
impl Snapshot {
    /// Whether the last commit is already on the upstream, where undoing it
    /// would rewrite history others may have.
    pub fn pushed(&self) -> bool {
        self.upstream.is_some() && self.ahead == 0
    }
    /// Whether there is anything to push: commits ahead of the upstream, or a
    /// branch with commits that has no upstream yet.
    pub fn can_push(&self) -> bool {
        self.last_commit.is_some() && (self.upstream.is_none() || self.ahead > 0)
    }
    /// Whether the upstream has commits to bring in, as of the last fetch.
    pub fn can_pull(&self) -> bool {
        self.upstream.is_some() && self.behind > 0
    }
    pub fn conflicts(&self) -> usize {
        self.entries.iter().filter(|e| e.conflict()).count()
    }
}
#[derive(Clone, Debug)]
pub enum Diff {
    /// Both sides in full, for the view to diff and colour: an absent side is empty.
    Text { old: String, new: String },
    /// A picture GPUI can draw, each side as it was: `None` where the file
    /// didn't exist.
    Image { old: Option<std::sync::Arc<gpui::Image>>, new: Option<std::sync::Arc<gpui::Image>> },
    Binary,
    /// Too large to show.
    Large,
    /// A file with a conflict to settle: its text, markers and all, or `None`
    /// when it isn't text or one side deleted it.
    Conflict { text: Option<String> },
}
#[derive(Clone)]
pub enum Operation {
    Stage(Vec<PathBuf>),
    Unstage(Vec<PathBuf>),
    Commit(String),
    /// Push the branch, setting its upstream on the first remote if it has none.
    Push,
    /// Fetch every remote.
    Fetch,
    /// Bring the upstream's commits in: the way Git is configured to (a merge
    /// when it isn't), or with `rebase` by replaying local commits on top.
    Pull { rebase: bool },
    /// Pull, then push.
    Sync,
    /// Settle conflicted files by taking one side of each whole.
    TakeSide { paths: Vec<PathBuf>, side: Side },
    /// Give up on what Git stopped in the middle of, going back to before it.
    Abort(InProgress),
    /// Carry on with it once its conflicts are settled.
    Continue(InProgress),
    /// Fold what is staged into the last commit, with this message, taking
    /// `drop` out of it: their changes stay in the working tree.
    Amend { message: String, drop: Vec<PathBuf> },
    /// Undo the last commit, keeping its changes staged.
    UndoCommit,
    /// Throw changes away. Under Unstaged, the working tree goes back to the
    /// index; under Staged, the file goes back to HEAD, both sides. Files Git
    /// would lose for good (untracked, or new since HEAD) go to the Trash.
    Discard { entries: Vec<Entry>, staged: bool },
    /// Put changes aside: everything, untracked files included, or only what is staged.
    Stash { staged_only: bool },
    /// Bring a stash's changes back and remove it from the list.
    StashPop(usize),
    /// Bring a stash's changes back and keep it.
    StashApply(usize),
    /// Throw a stash away.
    StashDrop(usize),
    /// Check out a local branch; uncommitted changes come along when they can.
    Switch(String),
    /// Check out a remote-tracking branch (`origin/feat`) as a new local
    /// branch that tracks it.
    SwitchRemote(String),
    /// Start a new branch at `HEAD` and check it out.
    CreateBranch(String),
}

fn command(root: &Path) -> Command {
    let mut cmd = stash_command(root);
    cmd.arg("--literal-pathspecs");
    cmd
}
/// `git stash` takes no paths here, and with `--literal-pathspecs` it leaves
/// untracked files behind, so it runs without.
fn stash_command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .env("GIT_OPTIONAL_LOCKS", "0");
    // Hooks (husky's pre-commit, pre-push) run tools like pnpm that live on the
    // shell's PATH, not the bare one an app from the Dock starts with.
    if let Some(path) = crate::agent::shell_path() {
        cmd.env("PATH", path);
    }
    cmd
}
fn checked(output: std::io::Result<Output>) -> Result<Vec<u8>, String> {
    let output = output.map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        // A merge names its conflicts on stdout, and says little on stderr.
        let (out, err) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        Err([out.trim(), err.trim()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n"))
    }
}
/// Runs with `paths` fed on stdin (`--pathspec-from-file`), so thousands of
/// them don't overflow the argument list.
fn with_paths(mut cmd: Command, paths: &[PathBuf]) -> Result<Vec<u8>, String> {
    cmd.args(["--pathspec-from-file=-", "--pathspec-file-nul"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut list = Vec::new();
    for p in paths {
        list.extend_from_slice(p.as_os_str().as_encoded_bytes());
        list.push(0);
    }
    let mut stdin = child.stdin.take().ok_or("No stdin for git.")?;
    // Written from a thread: git may fill stdout/stderr before reading it all.
    let writer = std::thread::spawn(move || stdin.write_all(&list));
    let output = child.wait_with_output();
    let _ = writer.join();
    checked(output)
}
/// Makes `folder` a repository of its own.
pub fn init(folder: &Path) -> Result<(), String> {
    run(folder, &["init", "-q"]).map(|_| ())
}
fn run(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    checked(command(root).args(args).output())
}
#[cfg(unix)]
fn path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(OsStr::from_bytes(bytes))
}
#[cfg(not(unix))]
fn path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).as_ref())
}
/// `status --porcelain=v2 --branch -z`: the branch headers, then one record per
/// changed file (a rename's record is followed by its old path).
struct Status {
    branch: String,
    detached: bool,
    entries: Vec<Entry>,
    upstream: Option<String>,
    ahead: usize,
    behind: usize,
}
fn parse_status(bytes: &[u8]) -> Status {
    let mut records = bytes.split(|b| *b == 0).filter(|r| !r.is_empty());
    let (mut head, mut oid, mut upstream, mut ahead, mut behind) = (None, None, None, 0, 0);
    let mut entries = Vec::new();
    while let Some(record) = records.next() {
        // Fields before the path: ordinary 8, renamed or copied 9, unmerged 10.
        let fields = match record[0] {
            b'#' => {
                let text = String::from_utf8_lossy(record);
                if let Some(name) = text.strip_prefix("# branch.head ") {
                    head = Some(name.to_owned());
                } else if let Some(sha) = text.strip_prefix("# branch.oid ") {
                    oid = Some(sha.to_owned());
                } else if let Some(name) = text.strip_prefix("# branch.upstream ") {
                    upstream = Some(name.to_owned());
                } else if let Some(ab) = text.strip_prefix("# branch.ab +") {
                    // "+2 -1": two ahead, one behind.
                    let mut counts = ab.split(" -").map(|n| n.trim().parse().unwrap_or(0));
                    (ahead, behind) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));
                }
                continue;
            }
            b'?' => {
                entries.push(Entry {
                    path: path(&record[2.min(record.len())..]),
                    original: None,
                    index: b'?',
                    worktree: b'?',
                    staged_stat: None,
                    unstaged_stat: None,
                    submodule: None,
                });
                continue;
            }
            b'1' => 8,
            b'2' => 9,
            b'u' => 10,
            _ => continue,
        };
        let mut parts = record.splitn(fields + 1, |b| *b == b' ');
        let xy = parts.nth(1).unwrap_or_default();
        let sub = parts.next().unwrap_or_default();
        let Some(name) = parts.nth(fields - 3) else { continue };
        if xy.len() != 2 {
            continue;
        }
        // v2 marks an unchanged side with '.', v1 (and the rest of the app) with ' '.
        let letter = |b: u8| if b == b'.' { b' ' } else { b };
        // `S<c><m><u>` for a submodule, `N...` otherwise; ahead and behind are counted later.
        let submodule = match sub {
            [b'S', _, m, u] => Some(Submodule { modified: *m == b'M', untracked: *u == b'U', ..Submodule::default() }),
            _ => None,
        };
        entries.push(Entry {
            path: path(name),
            original: if record[0] == b'2' { records.next().map(path) } else { None },
            index: letter(xy[0]),
            worktree: letter(xy[1]),
            staged_stat: None,
            unstaged_stat: None,
            submodule,
        });
    }
    // Detached: the commit, shortened as `rev-parse --short` would.
    let detached = head.as_deref() == Some("(detached)");
    let branch = match head.as_deref() {
        Some("(detached)") | None => oid.map(|o| o.chars().take(7).collect()).unwrap_or_default(),
        Some(name) => name.to_owned(),
    };
    Status { branch, detached, entries, upstream, ahead, behind }
}
pub fn snapshot(folder: &Path) -> Result<Snapshot, String> {
    let dirs = run(folder, &["rev-parse", "--show-toplevel", "--absolute-git-dir"])?;
    let mut dirs = dirs.split(|b| *b == b'\n');
    let (Some(root), Some(git_dir)) = (dirs.next().map(path), dirs.next().map(path)) else {
        return Err("Not a working tree.".into());
    };
    let Status { branch, detached, mut entries, upstream, ahead, behind } = parse_status(&run(
        &root,
        &["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"],
    )?);
    let numstat = |cached: bool| {
        let mut args = vec!["diff", "--numstat", "-z", "--no-ext-diff", "--no-textconv"];
        if cached {
            args.push("--cached");
        }
        run(&root, &args).map(|out| parse_numstat(&out)).unwrap_or_default()
    };
    let (staged, unstaged) = (numstat(true), numstat(false));
    let (staged, unstaged): (HashMap<_, _>, HashMap<_, _>) = (staged.into_iter().collect(), unstaged.into_iter().collect());
    // Counting reads every file: past a few hundred (an unignored `target/`),
    // the rest go without a count rather than read gigabytes on every refresh.
    let mut counted = 0;
    for entry in &mut entries {
        if let Some(submodule) = &mut entry.submodule {
            // Its diff is two `Subproject commit` lines: no count worth showing.
            *submodule = submodule_commits(&root, &entry.path, submodule.clone());
        } else if entry.untracked() {
            if counted < MAX_COUNTED {
                counted += 1;
                entry.unstaged_stat = line_count(&root.join(&entry.path)).map(|n| (n, 0));
            }
        } else {
            entry.staged_stat = staged.get(&entry.path).copied().flatten();
            entry.unstaged_stat = unstaged.get(&entry.path).copied().flatten();
        }
    }
    // Parents, then the message; fails before the first commit.
    let last_commit = run(&root, &["log", "-1", "--format=%P%x00%B"]).ok().and_then(|out| {
        let out = String::from_utf8_lossy(&out);
        let (parents, message) = out.split_once('\0')?;
        Some(LastCommit { message: message.trim_end().to_owned(), has_parent: !parents.trim().is_empty(), files: Vec::new() })
    });
    let last_commit = last_commit.map(|c| LastCommit { files: commit_files(&root), ..c });
    let mut worktrees = run(&root, &["worktree", "list", "--porcelain"]).map(|out| parse_worktrees(&out)).unwrap_or_default();
    // A submodule's main checkout is listed at its git directory
    // (`.git/modules/…`), not the folder it's checked out in.
    if let Some(main) = worktrees.first_mut().filter(|w| w.path == git_dir) {
        main.path = root.clone();
    }
    let stashes = run(&root, &["stash", "list", "--format=%gd%x1f%gs%x1f%cr"]).map(|out| parse_stashes(&out)).unwrap_or_default();
    let (local_branches, remote_branches) = branch_lists(&root);
    let state = in_progress(&git_dir);
    let submodules = submodules(&root);
    let head_branches = if detached { head_branches(&root, &local_branches) } else { Vec::new() };
    Ok(Snapshot { root, git_dir, branch, entries, upstream, ahead, behind, state, last_commit, worktrees, stashes, local_branches, remote_branches, detached, submodules, head_branches })
}
/// Branches pointing at `HEAD`: local, then remote-tracking ones no local branch shares a name with.
fn head_branches(root: &Path, local: &[String]) -> Vec<String> {
    let Ok(out) = run(root, &["for-each-ref", "--points-at", "HEAD", "--format=%(refname)", "refs/heads", "refs/remotes"]) else { return Vec::new() };
    let out = String::from_utf8_lossy(&out);
    let (mut heads, mut remotes) = (Vec::new(), Vec::new());
    for r in out.lines().filter(|r| !r.ends_with("/HEAD")) {
        if let Some(name) = r.strip_prefix("refs/heads/") {
            heads.push(name.to_owned());
        } else if let Some(name) = r.strip_prefix("refs/remotes/") {
            let short = name.split_once('/').map_or(name, |(_, b)| b);
            if !local.iter().any(|l| l == short) {
                remotes.push(name.to_owned());
            }
        }
    }
    heads.extend(remotes);
    heads
}
/// The submodules `.gitmodules` lists that are checked out (have a `.git` of their own).
fn submodules(root: &Path) -> Vec<PathBuf> {
    if !root.join(".gitmodules").is_file() {
        return Vec::new();
    }
    // `-z`: each record is the key, a newline, then the path.
    let Ok(out) = run(root, &["config", "-z", "-f", ".gitmodules", "--get-regexp", r"^submodule\..*\.path$"]) else { return Vec::new() };
    out.split(|b| *b == 0)
        .filter_map(|record| record.splitn(2, |b| *b == b'\n').nth(1))
        .filter(|p| !p.is_empty())
        .map(|p| root.join(path(p)))
        .filter(|p| p.join(".git").exists())
        .collect()
}
/// How far a submodule's checkout is from the commits its parent records:
/// ahead and behind `HEAD`'s, and whether it differs from the index's.
fn submodule_commits(root: &Path, relative: &Path, mut submodule: Submodule) -> Submodule {
    let dir = root.join(relative);
    let recorded = |tree: &str| {
        let spec = format!("{tree}:{}", relative.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"));
        run(root, &["rev-parse", "-q", "--verify", &spec]).ok().map(|o| String::from_utf8_lossy(&o).trim().to_owned())
    };
    let Some(head) = run(&dir, &["rev-parse", "-q", "--verify", "HEAD"]).ok().map(|o| String::from_utf8_lossy(&o).trim().to_owned()) else {
        return submodule;
    };
    // `:path` is the index's entry; a new submodule has none in `HEAD`.
    submodule.unstaged_commit = recorded("").is_none_or(|index| index != head);
    if let Some(base) = recorded("HEAD").filter(|base| *base != head) {
        let range = format!("{base}...{head}");
        if let Ok(out) = run(&dir, &["rev-list", "--left-right", "--count", &range]) {
            let out = String::from_utf8_lossy(&out);
            let mut counts = out.split_whitespace().map(|n| n.parse().unwrap_or(0));
            (submodule.behind, submodule.ahead) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));
        }
    }
    submodule
}
/// Local branches, most recently committed to first, then remote-tracking ones by name.
fn branch_lists(root: &Path) -> (Vec<String>, Vec<String>) {
    let refs = |args: &[&str], prefix: &str| -> Vec<String> {
        run(root, args)
            .map(|out| {
                String::from_utf8_lossy(&out)
                    .lines()
                    .filter(|r| !r.ends_with("/HEAD"))
                    .filter_map(|r| r.strip_prefix(prefix))
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    };
    (
        refs(&["for-each-ref", "--sort=-committerdate", "--format=%(refname)", "refs/heads"], "refs/heads/"),
        refs(&["for-each-ref", "--format=%(refname)", "refs/remotes"], "refs/remotes/"),
    )
}
/// Whether `name` would make a valid new branch name, by `git check-ref-format`'s rules.
pub fn valid_branch_name(name: &str) -> bool {
    !name.is_empty()
        && name != "@"
        && !name.starts_with('-')
        && !name.ends_with('.')
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("@{")
        && !name.chars().any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
        && name.split('/').all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}
/// `--numstat -z` records: counts and a path, or counts, nothing, and two paths for a rename.
fn parse_numstat(bytes: &[u8]) -> Vec<(PathBuf, Option<(u32, u32)>)> {
    let mut fields = bytes.split(|b| *b == 0);
    let mut out = Vec::new();
    while let Some(record) = fields.next() {
        let mut parts = record.splitn(3, |b| *b == b'\t');
        let (Some(adds), Some(dels), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let number = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<u32>().ok();
        let stat = number(adds).zip(number(dels));
        let name = if name.is_empty() {
            // A rename: the old path, then the new one.
            let _ = fields.next();
            match fields.next() {
                Some(new) => new,
                None => break,
            }
        } else {
            name
        };
        out.push((path(name), stat));
    }
    out
}

/// Untracked files whose lines a refresh counts.
const MAX_COUNTED: usize = 500;

/// Lines in an untracked file, when it is small enough and text.
fn line_count(file: &Path) -> Option<u32> {
    if std::fs::metadata(file).ok()?.len() > 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(file).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let lines = bytes.iter().filter(|b| **b == b'\n').count() + usize::from(bytes.last().is_some_and(|b| *b != b'\n'));
    Some(lines as u32)
}

/// One side of a file's change: HEAD → index when `staged`, index → working tree otherwise.
/// Files past this size aren't diffed in the view.
const MAX_DIFF: usize = 2 * 1024 * 1024;

/// Images past this size aren't shown side by side.
const MAX_IMAGE: usize = 32 * 1024 * 1024;

/// The format of an image file GPUI can draw, by its extension. SVGs stay
/// text, so their change reads as a diff of the markup.
fn image_format(path: &Path) -> Option<gpui::ImageFormat> {
    use gpui::ImageFormat::*;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => Png,
        "jpg" | "jpeg" => Jpeg,
        "gif" => Gif,
        "webp" => Webp,
        "bmp" => Bmp,
        "tif" | "tiff" => Tiff,
        _ => return None,
    })
}

/// A blob from the object store, as `git show` prints it: `HEAD:path` or `:path`.
fn blob(root: &Path, spec: &Path, staged_side: &str) -> Option<Vec<u8>> {
    let mut arg = OsString::from(staged_side);
    // A path in a tree is always `/`-separated, also on Windows.
    #[cfg(windows)]
    arg.push(spec.to_string_lossy().replace('\\', "/"));
    #[cfg(not(windows))]
    arg.push(spec.as_os_str());
    command(root).arg("show").arg(arg).output().ok().filter(|o| o.status.success()).map(|o| o.stdout)
}

/// The changes a commit message is written for, as a summary and a patch: what
/// is staged, or everything (untracked files by name) when nothing is. The
/// patch is cut short past `limit` bytes so a huge change stays a small prompt.
pub fn changes_for_message(root: &Path, limit: usize) -> Result<String, String> {
    let text = |args: &[&str]| run(root, args).map(|out| String::from_utf8_lossy(&out).into_owned());
    let staged = text(&["diff", "--cached", "--no-ext-diff", "--stat"])?;
    let (stat, patch, untracked) = if staged.trim().is_empty() {
        let untracked = text(&["ls-files", "--others", "--exclude-standard"])?;
        let (stat, patch) = if run(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok() {
            (text(&["diff", "HEAD", "--no-ext-diff", "--stat"])?, text(&["diff", "HEAD", "--no-ext-diff", "--no-color"])?)
        } else {
            Default::default()
        };
        (stat, patch, untracked)
    } else {
        (staged, text(&["diff", "--cached", "--no-ext-diff", "--no-color"])?, String::new())
    };
    if stat.trim().is_empty() && untracked.trim().is_empty() {
        return Err("No changes to describe".into());
    }
    let mut out = stat;
    if !untracked.trim().is_empty() {
        out.push_str("\nNew files:\n");
        out.push_str(&untracked);
    }
    out.push('\n');
    if patch.len() > limit {
        let mut end = limit;
        while !patch.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&patch[..end]);
        out.push_str("\n… (diff cut short)\n");
    } else {
        out.push_str(&patch);
    }
    Ok(out)
}

/// One side of a file's change: HEAD → index when `staged`, index → working tree
/// otherwise, as the two texts.
pub fn diff(root: &Path, entry: &Entry, staged: bool) -> Result<Diff, String> {
    if entry.conflict() {
        let text = std::fs::read(root.join(&entry.path)).ok().filter(|b| b.len() <= MAX_DIFF && !b.contains(&0));
        return Ok(Diff::Conflict { text: text.and_then(|b| String::from_utf8(b).ok()) });
    }
    // A rename's old side lives at its old path.
    let before_path = entry.original.as_deref().unwrap_or(&entry.path);
    let (old, new) = if staged {
        (blob(root, before_path, "HEAD:"), blob(root, &entry.path, ":"))
    } else if entry.untracked() {
        (None, std::fs::read(root.join(&entry.path)).ok())
    } else {
        let index = if matches!(entry.index, b'R' | b'C') { &entry.path } else { before_path };
        (blob(root, index, ":"), std::fs::read(root.join(&entry.path)).ok())
    };
    Ok(sides(&entry.path, old, new))
}

/// Two sides of a file at `path`, as the view shows them: pictures, text, or
/// too big or binary to show.
fn sides(path: &Path, old: Option<Vec<u8>>, new: Option<Vec<u8>>) -> Diff {
    if let Some(format) = image_format(path) {
        let side = |bytes: Option<Vec<u8>>| bytes.filter(|b| !b.is_empty()).map(|b| std::sync::Arc::new(gpui::Image::from_bytes(format, b)));
        let (old, new) = (side(old), side(new));
        if old.iter().chain(&new).any(|i| i.bytes.len() > MAX_IMAGE) {
            return Diff::Large;
        }
        return Diff::Image { old, new };
    }
    let (old, new) = (old.unwrap_or_default(), new.unwrap_or_default());
    if old.len() > MAX_DIFF || new.len() > MAX_DIFF {
        return Diff::Large;
    }
    let text = |bytes: Vec<u8>| (!bytes.contains(&0)).then(|| String::from_utf8(bytes).ok()).flatten();
    match (text(old), text(new)) {
        (Some(old), Some(new)) => Diff::Text { old, new },
        _ => Diff::Binary,
    }
}
// ── History ──────────────────────────────────────────────────────────────────

/// How many commits the commit graph reads.
pub const LOG_LIMIT: usize = 3000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    /// The checked-out branch, or a detached HEAD.
    Head,
    Branch,
    Remote,
    Tag,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub name: String,
    pub kind: RefKind,
}
/// A commit as the commit graph lists it.
#[derive(Clone, Debug)]
pub struct LogCommit {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Seconds since the epoch.
    pub time: i64,
    pub subject: String,
    pub refs: Vec<Ref>,
}

/// `log --format=%D` decorations, e.g. `HEAD -> main, origin/main, tag: v1`.
fn parse_refs(decorations: &str) -> Vec<Ref> {
    let mut out = vec![];
    for part in decorations.split(", ").map(str::trim).filter(|p| !p.is_empty()) {
        let (name, kind) = if let Some(branch) = part.strip_prefix("HEAD -> ") {
            (branch, RefKind::Head)
        } else if part == "HEAD" {
            ("HEAD", RefKind::Head)
        } else if let Some(tag) = part.strip_prefix("tag: ") {
            (tag, RefKind::Tag)
        } else if part.ends_with("/HEAD") {
            continue;
        } else if part.contains('/') && !part.starts_with("refs/") {
            (part, RefKind::Remote)
        } else {
            (part, RefKind::Branch)
        };
        out.push(Ref { name: name.to_owned(), kind });
    }
    out
}

/// History newest first, in an order the graph lays out well: of `branch`
/// alone, or of every local and remote-tracking branch and tag. A repository
/// with no commits has an empty history.
pub fn log(root: &Path, limit: usize, branch: Option<&str>) -> Result<Vec<LogCommit>, String> {
    if run(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_err() && run(root, &["for-each-ref", "--count=1"]).is_ok_and(|o| o.is_empty()) {
        return Ok(Vec::new());
    }
    let n = format!("-n{limit}");
    let base = ["log", "--date-order", &n, "--no-show-signature", "--decorate=short", "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D%x1e"];
    let out = match branch {
        // `--end-of-options`, so a branch can't be read as a flag.
        Some(branch) => run(root, &[&base[..], &["--end-of-options", branch, "--"]].concat())?,
        // A detached or unborn HEAD may not resolve; the branches still do.
        None => run(root, &[&base[..], &["--branches", "--remotes", "--tags", "HEAD", "--"]].concat())
            .or_else(|_| run(root, &[&base[..], &["--branches", "--remotes", "--tags", "--"]].concat()))?,
    };
    Ok(parse_log(&String::from_utf8_lossy(&out)))
}

/// Local branches, then remote-tracking ones, by name.
pub fn branches(root: &Path) -> Result<Vec<String>, String> {
    let out = run(root, &["for-each-ref", "--format=%(refname)", "refs/heads", "refs/remotes"])?;
    Ok(String::from_utf8_lossy(&out)
        .lines()
        .filter(|r| !r.ends_with("/HEAD"))
        .filter_map(|r| r.strip_prefix("refs/heads/").or_else(|| r.strip_prefix("refs/remotes/")))
        .map(String::from)
        .collect())
}

/// Fetch every remote, pruning branches gone from them, with their tags.
pub fn fetch(root: &Path) -> Result<(), String> {
    let mut cmd = command(root);
    // Never wait on a credential prompt nobody can see.
    cmd.env("GIT_TERMINAL_PROMPT", "0").args(["fetch", "--all", "--prune", "--tags"]);
    checked(cmd.output()).map(|_| ())
}
/// Fetch the branch's remote without being asked to, to learn whether it has
/// moved: nothing is pruned, and nothing may come up asking for a password.
pub fn fetch_quietly(root: &Path) -> Result<(), String> {
    let mut cmd = command(root);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .args(["-c", "core.askPass=", "fetch", "--quiet"]);
    checked(cmd.output()).map(|_| ())
}
/// How many files are left in conflict.
pub fn conflicted(root: &Path) -> usize {
    run(root, &["diff", "--name-only", "--diff-filter=U", "-z"]).map_or(0, |out| out.split(|b| *b == 0).filter(|p| !p.is_empty()).count())
}
/// A command that may merge, rebase or commit along the way: no prompt nobody
/// can see, no editor for a message, and (as with stashes) every path as Git reads it.
fn joining(root: &Path) -> Command {
    let mut cmd = stash_command(root);
    cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true");
    cmd
}
fn push(root: &Path) -> Result<(), String> {
    // Never wait on a credential prompt nobody can see.
    let push = || {
        let mut cmd = command(root);
        cmd.env("GIT_TERMINAL_PROMPT", "0").arg("push");
        cmd
    };
    if run(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).is_ok() {
        checked(push().output())?;
    } else {
        let remotes = run(root, &["remote"])?;
        let remotes = String::from_utf8_lossy(&remotes);
        let remote = if remotes.lines().any(|r| r == "origin") { "origin" } else { remotes.lines().next().ok_or("No remote to push to.")? };
        checked(push().args(["-u", remote, "HEAD"]).output())?;
    }
    Ok(())
}
fn pull(root: &Path, rebase: bool) -> Result<(), String> {
    let set = |key: &str| run(root, &["config", "--get", key]).is_ok();
    let mut cmd = joining(root);
    cmd.arg("pull");
    if rebase {
        cmd.arg("--rebase");
    } else if !set("pull.rebase") && !set("pull.ff") {
        // Unconfigured, Git refuses to pick a way for branches that diverged: merge, its old default.
        cmd.arg("--no-rebase");
    }
    checked(cmd.output()).map(|_| ())
}
/// Settle each conflicted path with one side's file: checked out and staged,
/// or removed where that side had deleted it.
fn take_side(root: &Path, paths: &[PathBuf], side: Side) -> Result<(), String> {
    let stage = match side {
        Side::Current => b'2',
        Side::Incoming => b'3',
    };
    // `<mode> <object> <stage>\t<path>`, one record per side a path has.
    let unmerged = run(root, &["ls-files", "--unmerged", "-z"])?;
    let has: std::collections::HashSet<PathBuf> = unmerged
        .split(|b| *b == 0)
        .filter_map(|record| {
            let tab = record.iter().position(|b| *b == b'\t')?;
            (tab > 0 && record[tab - 1] == stage).then(|| path(&record[tab + 1..]))
        })
        .collect();
    let (keep, gone): (Vec<PathBuf>, Vec<PathBuf>) = paths.iter().cloned().partition(|p| has.contains(p));
    if !keep.is_empty() {
        let mut cmd = command(root);
        cmd.args(["checkout", if side == Side::Current { "--ours" } else { "--theirs" }]);
        with_paths(cmd, &keep)?;
        let mut cmd = command(root);
        cmd.args(["add", "-A"]);
        with_paths(cmd, &keep)?;
    }
    if !gone.is_empty() {
        let mut cmd = command(root);
        cmd.args(["rm", "-q", "-f", "--ignore-unmatch"]);
        with_paths(cmd, &gone)?;
    }
    Ok(())
}

/// A stretch of a conflicted file where both sides changed, between its markers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictBlock {
    pub current: String,
    pub incoming: String,
    /// What the markers call each side: `HEAD`, a branch, a commit.
    pub current_name: String,
    pub incoming_name: String,
    /// The block as it stands in the file, markers included.
    raw: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictPiece {
    /// Lines both sides agree on.
    Text(String),
    Block(ConflictBlock),
}
/// What a block is settled with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    Current,
    Incoming,
    /// The current side's lines, then the incoming ones.
    Both,
}
impl ConflictBlock {
    /// The block's lines as they stand in the file, markers included.
    pub fn raw_lines(&self) -> impl Iterator<Item = &str> {
        self.raw.split_inclusive('\n')
    }
}
/// A conflicted file's text as the lines around its conflicts and the
/// conflicts themselves. A block left unclosed is plain text.
pub fn conflict_pieces(text: &str) -> Vec<ConflictPiece> {
    #[derive(PartialEq)]
    enum In {
        Text,
        Current,
        Base,
        Incoming,
    }
    let marker = |line: &str, mark: &str| line.strip_prefix(mark).map(|rest| rest.trim().to_owned()).filter(|_| line[mark.len()..].starts_with([' ', '\n', '\r']) || line.len() == mark.len());
    let mut pieces = Vec::new();
    let (mut plain, mut at) = (String::new(), In::Text);
    let mut block = ConflictBlock { current: String::new(), incoming: String::new(), current_name: String::new(), incoming_name: String::new(), raw: String::new() };
    for line in text.split_inclusive('\n') {
        if at == In::Text {
            if let Some(name) = marker(line, "<<<<<<<") {
                block.current_name = name;
                block.raw.push_str(line);
                at = In::Current;
            } else {
                plain.push_str(line);
            }
            continue;
        }
        block.raw.push_str(line);
        if at != In::Incoming && marker(line, "=======").is_some() {
            at = In::Incoming;
        } else if at == In::Current && marker(line, "|||||||").is_some() {
            at = In::Base;
        } else if at == In::Incoming && let Some(name) = marker(line, ">>>>>>>") {
            block.incoming_name = name;
            if !plain.is_empty() {
                pieces.push(ConflictPiece::Text(std::mem::take(&mut plain)));
            }
            pieces.push(ConflictPiece::Block(std::mem::replace(
                &mut block,
                ConflictBlock { current: String::new(), incoming: String::new(), current_name: String::new(), incoming_name: String::new(), raw: String::new() },
            )));
            at = In::Text;
        } else {
            match at {
                In::Current => block.current.push_str(line),
                In::Incoming => block.incoming.push_str(line),
                _ => {}
            }
        }
    }
    plain.push_str(&block.raw);
    if !plain.is_empty() {
        pieces.push(ConflictPiece::Text(plain));
    }
    pieces
}
/// `text` with its `index`th conflict settled, the others left standing.
/// `None` when that block isn't `expected` anymore: the file changed since it was shown.
pub fn resolve_conflict(text: &str, index: usize, expected: &ConflictBlock, take: Take) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let (mut n, mut found) = (0, false);
    for piece in conflict_pieces(text) {
        match piece {
            ConflictPiece::Text(plain) => out.push_str(&plain),
            ConflictPiece::Block(block) => {
                if n == index {
                    if &block != expected {
                        return None;
                    }
                    found = true;
                    match take {
                        Take::Current => out.push_str(&block.current),
                        Take::Incoming => out.push_str(&block.incoming),
                        Take::Both => {
                            out.push_str(&block.current);
                            // A side that ended the file without a newline still gets its own line.
                            if !block.current.is_empty() && !block.current.ends_with('\n') {
                                out.push('\n');
                            }
                            out.push_str(&block.incoming);
                        }
                    }
                } else {
                    out.push_str(&block.raw);
                }
                n += 1;
            }
        }
    }
    found.then_some(out)
}
/// Settle one conflict in a file on disk, as it stands there now.
pub fn resolve_conflict_in(file: &Path, index: usize, expected: &ConflictBlock, take: Take) -> Result<String, String> {
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let settled = resolve_conflict(&text, index, expected, take).ok_or("The file changed since this conflict was shown.")?;
    std::fs::write(file, &settled).map_err(|e| e.to_string())?;
    Ok(settled)
}
fn parse_log(text: &str) -> Vec<LogCommit> {
    text.split('\x1e')
        .filter_map(|record| {
            let f: Vec<&str> = record.trim_start_matches('\n').split('\x1f').collect();
            (f.len() >= 7).then(|| LogCommit {
                sha: f[0].to_owned(),
                parents: f[1].split_whitespace().map(String::from).collect(),
                author: f[2].to_owned(),
                email: f[3].to_owned(),
                time: f[4].trim().parse().unwrap_or(0),
                subject: f[5].to_owned(),
                refs: parse_refs(f[6]),
            })
        })
        .collect()
}

/// Where every branch, tag and HEAD point, to tell whether history moved.
pub fn tips(root: &Path) -> String {
    let refs = run(root, &["for-each-ref", "--format=%(objectname) %(refname)"]).unwrap_or_default();
    let head = run(root, &["rev-parse", "-q", "HEAD"]).unwrap_or_default();
    format!("{}\n{}", String::from_utf8_lossy(&head).trim(), String::from_utf8_lossy(&refs))
}

/// A file a commit changed, against its first parent.
#[derive(Clone, Debug)]
pub struct ChangedFile {
    pub path: PathBuf,
    /// Where a renamed or copied file came from.
    pub old_path: Option<PathBuf>,
    /// `A`, `M`, `D`, `R`, `C` or `T`.
    pub status: u8,
    pub stat: Option<(u32, u32)>,
}
#[derive(Clone, Debug)]
pub struct CommitDetail {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub message: String,
    pub files: Vec<ChangedFile>,
}
impl CommitDetail {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
    /// The message past its subject line.
    pub fn body(&self) -> &str {
        self.message.split_once('\n').map(|(_, rest)| rest.trim()).unwrap_or_default()
    }
}

/// A commit's message and the files it changed against its first parent.
pub fn commit_detail(root: &Path, sha: &str) -> Result<CommitDetail, String> {
    let out = run(root, &["log", "-1", "--no-show-signature", "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%B", sha, "--"])?;
    let text = String::from_utf8_lossy(&out);
    let mut parts = text.splitn(6, '\0');
    let mut next = || parts.next().unwrap_or_default().to_owned();
    let (full, parents, author, email, time, message) = (next(), next(), next(), next(), next(), next());
    let parents: Vec<String> = parents.split_whitespace().map(String::from).collect();
    let full = full.trim().to_owned();
    let tree = |format: &str| {
        let mut args = vec!["diff-tree", "-r", "-M", "--no-commit-id", "--no-ext-diff", "-z", format];
        match parents.first() {
            Some(parent) => args.extend([parent.as_str(), full.as_str()]),
            None => args.extend(["--root", full.as_str()]),
        }
        run(root, &args)
    };
    let names = tree("--name-status")?;
    let stats = tree("--numstat").map(|out| parse_numstat(&out)).unwrap_or_default();
    let mut fields = names.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut files = Vec::new();
    while let (Some(status), Some(name)) = (fields.next(), fields.next()) {
        let status = status.first().copied().unwrap_or(b'M');
        let (old_path, path) = if matches!(status, b'R' | b'C') {
            let Some(new) = fields.next() else { break };
            (Some(self::path(name)), self::path(new))
        } else {
            (None, self::path(name))
        };
        let stat = stats.iter().find(|(p, _)| *p == path).and_then(|(_, stat)| *stat);
        files.push(ChangedFile { path, old_path, status, stat });
    }
    Ok(CommitDetail { sha: full, parents, author, email, time: time.trim().parse().unwrap_or(0), message: message.trim_end().to_owned(), files })
}

/// One file's change in commit `sha`, against its first parent `parent`.
pub fn commit_diff(root: &Path, sha: &str, parent: Option<&str>, file: &ChangedFile) -> Result<Diff, String> {
    let before = file.old_path.as_deref().unwrap_or(&file.path);
    let old = match (parent, file.status) {
        (_, b'A') | (None, _) => None,
        (Some(parent), _) => blob(root, before, &format!("{parent}:")),
    };
    let new = (file.status != b'D').then(|| blob(root, &file.path, &format!("{sha}:"))).flatten();
    Ok(sides(&file.path, old, new))
}

/// How a line of the working file differs from HEAD, for the file view's gutter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Added,
    Modified,
    /// Lines were removed just above this one.
    RemovedAbove,
    /// Lines were removed just below this one (the file's end).
    RemovedBelow,
}

/// The commit a run of lines last changed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    /// Empty for lines not committed yet.
    pub sha: String,
    pub author: String,
    /// Seconds since the epoch.
    pub time: i64,
    pub summary: String,
}
impl Commit {
    pub fn committed(&self) -> bool {
        !self.sha.is_empty()
    }
}

/// What Git knows about an open file: each line's change since HEAD and the
/// commit that last touched it, by line.
#[derive(Clone, Debug, Default)]
pub struct FileInfo {
    pub marks: Vec<Option<Mark>>,
    /// The file as HEAD has it, empty when HEAD doesn't.
    pub head: String,
    /// Each change since HEAD, in order.
    pub hunks: Vec<Hunk>,
    pub commits: Vec<Commit>,
    /// Each line's commit, as an index into `commits`.
    pub blame: Vec<Option<usize>>,
}

/// A run of lines changed since HEAD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// The working file's lines that replaced the old ones; empty when lines
    /// were only removed, at the line they were removed above (or the line
    /// count, when removed from the end).
    pub new: std::ops::Range<usize>,
    /// HEAD's lines this change removed or replaced; empty for an addition.
    pub old: std::ops::Range<usize>,
}
impl Hunk {
    /// Whether the gutter mark on working line `line`, of `count`, is this change's.
    pub fn marks(&self, line: usize, count: usize) -> bool {
        self.new.contains(&line) || (self.new.is_empty() && (self.new.start == line || (self.new.start == count && line + 1 == count)))
    }
}

/// The changes from `old` to `new`, each a run of lines that differ.
pub fn line_hunks(old: &str, new: &str) -> Vec<Hunk> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut joins = false;
    for op in similar::TextDiff::from_lines(old, new).ops() {
        if let similar::DiffOp::Equal { .. } = op {
            joins = false;
            continue;
        }
        let (o, n) = (op.old_range(), op.new_range());
        match hunks.last_mut() {
            Some(last) if joins => {
                last.old.end = o.end;
                last.new.end = n.end;
            }
            _ => hunks.push(Hunk { new: n, old: o }),
        }
        joins = true;
    }
    hunks
}

/// Per-line marks for `new` against `old`, as an editor gutter shows them.
pub fn line_marks(old: &str, new: &str) -> Vec<Option<Mark>> {
    use similar::DiffOp;
    let count = new.lines().count();
    let mut marks = vec![None; count];
    for op in similar::TextDiff::from_lines(old, new).ops() {
        match *op {
            DiffOp::Equal { .. } => {}
            DiffOp::Insert { new_index, new_len, .. } => {
                marks[new_index..(new_index + new_len).min(count)].fill(Some(Mark::Added));
            }
            DiffOp::Replace { new_index, new_len, .. } => {
                marks[new_index..(new_index + new_len).min(count)].fill(Some(Mark::Modified));
            }
            DiffOp::Delete { new_index, .. } => {
                if new_index < count {
                    marks[new_index].get_or_insert(Mark::RemovedAbove);
                } else if let Some(last) = marks.last_mut() {
                    last.get_or_insert(Mark::RemovedBelow);
                }
            }
        }
    }
    marks
}

/// `blame --porcelain`: a header per line, commit details the first time a
/// commit appears, then the line itself after a tab.
fn parse_blame(bytes: &[u8]) -> (Vec<Commit>, Vec<Option<usize>>) {
    let text = String::from_utf8_lossy(bytes);
    let mut commits: Vec<Commit> = Vec::new();
    let mut blame = Vec::new();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        if line.starts_with('\t') {
            blame.push(current);
            continue;
        }
        let mut words = line.splitn(2, ' ');
        let (key, value) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
        if key.len() == 40 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            let sha = if key.bytes().all(|b| b == b'0') { String::new() } else { key.to_owned() };
            current = Some(commits.iter().position(|c| c.sha == sha).unwrap_or_else(|| {
                commits.push(Commit { sha, author: String::new(), time: 0, summary: String::new() });
                commits.len() - 1
            }));
            continue;
        }
        let Some(commit) = current.map(|i| &mut commits[i]) else { continue };
        match key {
            "author" => commit.author = value.to_owned(),
            "author-time" => commit.time = value.parse().unwrap_or(0),
            "summary" => commit.summary = value.to_owned(),
            _ => {}
        }
    }
    (commits, blame)
}

/// Gutter marks and blame for a file in a working tree; `None` outside one or
/// for an ignored file.
pub fn file_info(file: &Path) -> Option<FileInfo> {
    // Git reports the top level with symlinks resolved.
    let file = &dunce::canonicalize(file).ok()?;
    let folder = file.parent()?;
    let top = run(folder, &["rev-parse", "--show-toplevel"]).ok()?;
    let root = path(top.trim_ascii_end());
    let relative = file.strip_prefix(&root).ok()?;
    let text = std::fs::read(file).ok().filter(|b| b.len() <= MAX_DIFF && !b.contains(&0))?;
    let text = String::from_utf8(text).ok()?;
    let head = blob(&root, relative, "HEAD:").and_then(|b| String::from_utf8(b).ok());
    if head.is_none() && checked(command(&root).args(["check-ignore", "-q", "--"]).arg(relative).output()).is_ok() {
        return None;
    }
    let marks = line_marks(head.as_deref().unwrap_or(""), &text);
    let hunks = line_hunks(head.as_deref().unwrap_or(""), &text);
    let (commits, blame) = head
        .is_some()
        .then(|| checked(command(&root).args(["blame", "--porcelain", "--"]).arg(relative).output()).ok())
        .flatten()
        .map(|out| parse_blame(&out))
        .unwrap_or_default();
    Some(FileInfo { marks, head: head.unwrap_or_default(), hunks, commits, blame })
}

/// Blame for `text` as if it were `file`'s contents, which may differ from
/// what's on disk: a diff's old or new side. Lines HEAD doesn't have are
/// uncommitted. `None` outside a repository or for a file HEAD doesn't have.
pub fn blame_text(file: &Path, text: &str) -> Option<FileInfo> {
    use std::io::Write;
    // The file may be gone, as one a diff deletes, but its folder usually isn't.
    let folder = dunce::canonicalize(file.parent()?).ok()?;
    let top = run(&folder, &["rev-parse", "--show-toplevel"]).ok()?;
    let root = path(top.trim_ascii_end());
    let relative = folder.join(file.file_name()?);
    let relative = relative.strip_prefix(&root).ok()?;
    let mut child = command(&root)
        .args(["blame", "--porcelain", "--contents", "-", "--"])
        .arg(relative)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let text = text.to_owned();
    // Written alongside the read, so a large file can't fill both pipes.
    let writer = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    let out = checked(child.wait_with_output()).ok()?;
    let _ = writer.join();
    let (commits, blame) = parse_blame(&out);
    Some(FileInfo { commits, blame, ..Default::default() })
}

pub fn operate(root: &Path, operation: Operation) -> Result<(), String> {
    match operation {
        Operation::Stage(paths) | Operation::Unstage(paths) if paths.is_empty() => return Ok(()),
        Operation::Stage(paths) => {
            let mut cmd = command(root);
            cmd.args(["add", "-A"]);
            with_paths(cmd, &paths)?;
        }
        Operation::Unstage(paths) => {
            let has_head = run(root, &["rev-parse", "--verify", "HEAD"]).is_ok();
            let mut cmd = command(root);
            if has_head {
                cmd.args(["reset", "-q", "HEAD"]);
            } else {
                cmd.args(["rm", "--cached", "-f", "-q"]);
            }
            with_paths(cmd, &paths)?;
        }
        Operation::Commit(message) if message.trim().is_empty() => {
            return Err("Enter a commit message.".into());
        }
        Operation::Commit(message) => {
            checked(command(root).arg("commit").arg("-m").arg(OsString::from(message)).output())?;
        }
        Operation::Push => push(root)?,
        Operation::Fetch => fetch(root)?,
        Operation::Pull { rebase } => pull(root, rebase)?,
        Operation::Sync => {
            pull(root, false)?;
            push(root)?;
        }
        Operation::TakeSide { paths, side } => take_side(root, &paths, side)?,
        Operation::Abort(state) => {
            checked(joining(root).args([state.name(), "--abort"]).output())?;
        }
        Operation::Continue(InProgress::Merge) => {
            checked(joining(root).args(["commit", "--no-edit"]).output())?;
        }
        Operation::Continue(state) => {
            // A commit whose changes are all upstream already has nothing left to replay.
            let empty = state == InProgress::Rebase && conflicted(root) == 0 && run(root, &["diff", "--cached", "--quiet"]).is_ok();
            checked(joining(root).args([state.name(), if empty { "--skip" } else { "--continue" }]).output())?;
        }
        Operation::Stash { staged_only } => {
            let mode = if staged_only { "--staged" } else { "--include-untracked" };
            checked(stash_command(root).args(["stash", "push", "-q", mode]).output())?;
        }
        // `--index` puts back what was staged as staged, as it was when stashed.
        Operation::StashPop(index) => {
            checked(stash_command(root).args(["stash", "pop", "-q", "--index"]).arg(format!("stash@{{{index}}}")).output())?;
        }
        Operation::StashApply(index) => {
            checked(stash_command(root).args(["stash", "apply", "-q", "--index"]).arg(format!("stash@{{{index}}}")).output())?;
        }
        Operation::StashDrop(index) => {
            checked(stash_command(root).args(["stash", "drop", "-q"]).arg(format!("stash@{{{index}}}")).output())?;
        }
        Operation::Amend { message, .. } if message.trim().is_empty() => {
            return Err("Enter a commit message.".into());
        }
        Operation::Amend { message, drop } => {
            // The index takes the parent's side of each dropped file, so the
            // amended commit leaves it as it was before.
            if !drop.is_empty() {
                let mut cmd = command(root);
                if run(root, &["rev-parse", "--verify", "-q", "HEAD~1"]).is_ok() {
                    cmd.args(["reset", "-q", "HEAD~1", "--"]);
                } else {
                    cmd.args(["rm", "--cached", "-q", "-f", "--ignore-unmatch", "--"]);
                }
                checked(cmd.args(&drop).output())?;
            }
            let amended = checked(command(root).args(["commit", "--amend", "-m"]).arg(OsString::from(message)).output());
            if amended.is_err() && !drop.is_empty() {
                // Nothing was amended, so the dropped files go back as committed.
                let _ = checked(command(root).args(["reset", "-q", "HEAD", "--"]).args(&drop).output());
            }
            amended?;
        }
        Operation::Discard { entries, staged } => discard(root, &entries, staged)?,
        // `--end-of-options`, so a name can't be read as a flag.
        Operation::Switch(branch) => {
            run(root, &["switch", "-q", "--end-of-options", &branch])?;
        }
        Operation::SwitchRemote(remote) => {
            run(root, &["switch", "-q", "--track", "--end-of-options", &remote])?;
        }
        Operation::CreateBranch(name) => {
            let name = name.trim();
            if !valid_branch_name(name) {
                return Err(format!("\"{name}\" isn't a valid branch name."));
            }
            run(root, &["switch", "-q", "-c", name])?;
        }
        Operation::UndoCommit => {
            if run(root, &["rev-parse", "--verify", "-q", "HEAD~1"]).is_ok() {
                run(root, &["reset", "--soft", "-q", "HEAD~1"])?;
            } else {
                // The first commit: the branch goes back to having none, the index stays.
                run(root, &["update-ref", "-d", "HEAD"])?;
            }
        }
    }
    Ok(())
}

/// What discarding takes: paths to check out from the index, from HEAD, to
/// drop from the index, and files to move to the Trash once Git lets go.
fn discard(root: &Path, entries: &[Entry], staged: bool) -> Result<(), String> {
    let (mut from_index, mut from_head, mut untrack, mut trash) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    // A submodule's checkout is its own repository's to discard; only a staged
    // pointer move (back to `HEAD`'s commit) is undone from here.
    for e in entries.iter().filter(|e| !e.conflict() && (e.submodule.is_none() || (staged && e.index == b'M'))) {
        let side = if staged { e.index } else { e.worktree };
        if e.untracked() {
            trash.push(e.path.clone());
        } else if matches!(side, b'R' | b'C') {
            // The new path goes; a rename's old one comes back.
            untrack.push(e.path.clone());
            trash.push(e.path.clone());
            if side == b'R' {
                let original = e.original.clone().into_iter();
                if staged { from_head.extend(original) } else { from_index.extend(original) }
            }
        } else if staged && e.index == b'A' {
            untrack.push(e.path.clone());
            trash.push(e.path.clone());
        } else if staged {
            from_head.push(e.path.clone());
        } else {
            from_index.push(e.path.clone());
        }
    }
    if !from_index.is_empty() {
        let mut cmd = command(root);
        cmd.args(["checkout", "-q"]);
        with_paths(cmd, &from_index)?;
    }
    if !from_head.is_empty() {
        let mut cmd = command(root);
        cmd.args(["checkout", "-q", "HEAD"]);
        with_paths(cmd, &from_head)?;
    }
    if !untrack.is_empty() {
        let mut cmd = command(root);
        cmd.args(["rm", "--cached", "-q", "-f", "--ignore-unmatch"]);
        with_paths(cmd, &untrack)?;
    }
    for path in trash {
        let file = root.join(&path);
        if file.symlink_metadata().is_ok() {
            crate::trash::trash(&file).map_err(|e| format!("Couldn't move {} to the {}: {e}", path.display(), crate::platform::TRASH))?;
        }
    }
    Ok(())
}

// ── Links to the remote ─────────────────────────────────────────────────────

/// A repository's web home, from a remote URL in any of git's spellings:
/// `git@host:owner/repo.git`, `ssh://git@host:22/owner/repo`, `https://user@host/owner/repo.git`.
fn web_base(remote: &str) -> Option<String> {
    let remote = remote.trim();
    let (host, path) = if let Some((_, rest)) = remote.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        // An ssh port isn't the web one.
        let host = if remote.starts_with("http") { host } else { host.split(':').next()? };
        (host, path)
    } else {
        // scp-like: [user@]host:path
        let (authority, path) = remote.split_once(':')?;
        (authority.rsplit_once('@').map_or(authority, |(_, h)| h), path)
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() {
        return None;
    }
    // GitHub's ssh-over-https host serves the same repositories.
    let host = if host == "ssh.github.com" { "github.com" } else { host };
    Some(format!("https://{host}/{path}"))
}

/// Percent-encodes what can't sit in a URL path as is, keeping `/`.
fn encode_path(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The page showing `path` at `reference`, its lines (1-based) marked as each
/// host spells them.
fn web_url(base: &str, reference: &str, commit: bool, path: &str, lines: Option<(usize, usize)>) -> String {
    let host = base.trim_start_matches("https://").split('/').next().unwrap_or_default();
    let (reference, path) = (encode_path(reference), encode_path(path));
    let range = |first: usize, last: usize, sep: &str, again: &str| {
        if first == last { format!("{first}") } else { format!("{first}{sep}{again}{last}") }
    };
    if host.contains("gitlab") {
        let hash = lines.map(|(a, b)| format!("#L{}", range(a, b, "-", ""))).unwrap_or_default();
        format!("{base}/-/blob/{reference}/{path}{hash}")
    } else if host.contains("bitbucket") {
        let hash = lines.map(|(a, b)| format!("#lines-{}", range(a, b, ":", ""))).unwrap_or_default();
        format!("{base}/src/{reference}/{path}{hash}")
    } else if host.contains("codeberg") || host.contains("gitea") || host.contains("forgejo") {
        let kind = if commit { "commit" } else { "branch" };
        let hash = lines.map(|(a, b)| format!("#L{}", range(a, b, "-", "L"))).unwrap_or_default();
        format!("{base}/src/{kind}/{reference}/{path}{hash}")
    } else {
        // GitHub, and the many hosts that copy its layout.
        let hash = lines.map(|(a, b)| format!("#L{}", range(a, b, "-", "L"))).unwrap_or_default();
        format!("{base}/blob/{reference}/{path}{hash}")
    }
}

/// A link to `file` (and `lines`, 1-based) on its repository's remote. It
/// names the branch the remote tracks for HEAD, or — as a `permalink`, or when
/// the branch isn't on the remote — the commit HEAD is at.
pub fn remote_link(file: &Path, lines: Option<(usize, usize)>, permalink: bool) -> Result<String, String> {
    let dir = if file.is_dir() { file } else { file.parent().ok_or("No folder.")? };
    let text = |root: &Path, args: &[&str]| run(root, args).map(|out| String::from_utf8_lossy(&out).trim().to_owned());
    let root = PathBuf::from(text(dir, &["rev-parse", "--show-toplevel"]).map_err(|_| "Not in a Git repository.")?);
    let canonical = |p: &Path| dunce::canonicalize(&p).unwrap_or_else(|_| p.to_path_buf());
    let relative = canonical(file)
        .strip_prefix(canonical(&root))
        .map_err(|_| "Outside the repository.")?
        .to_string_lossy()
        .into_owned();
    // `origin/feature/x`: the remote, then its name for the branch.
    let upstream = text(&root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]).ok().filter(|u| !u.is_empty());
    let remotes = text(&root, &["remote"]).unwrap_or_default();
    let remotes: Vec<&str> = remotes.lines().collect();
    let tracked = upstream.as_deref().and_then(|u| {
        let remote = remotes.iter().filter(|r| u.starts_with(&format!("{r}/"))).max_by_key(|r| r.len())?;
        Some((remote.to_string(), u[remote.len() + 1..].to_string()))
    });
    let remote = match &tracked {
        Some((remote, _)) => remote.clone(),
        None if remotes.contains(&"origin") => "origin".into(),
        None => remotes.first().ok_or("This repository has no remote.")?.to_string(),
    };
    let url = text(&root, &["remote", "get-url", &remote])?;
    let base = web_base(&url).ok_or_else(|| format!("Can't make a web link from {url}"))?;
    let (reference, commit) = match tracked {
        Some((_, branch)) if !permalink => (branch, false),
        _ => (text(&root, &["rev-parse", "HEAD"]).map_err(|_| "Nothing has been committed yet.")?, true),
    };
    Ok(web_url(&base, &reference, commit, &relative, lines))
}

#[cfg(test)]
mod tests {
    #[test]
    fn web_links_from_remote_urls() {
        for url in [
            "git@github.com:blackmann/chat.git",
            "ssh://git@ssh.github.com:443/blackmann/chat.git",
            "https://token@github.com/blackmann/chat",
            "https://github.com/blackmann/chat.git/",
        ] {
            assert_eq!(web_base(url).as_deref(), Some("https://github.com/blackmann/chat"), "{url}");
        }
        assert_eq!(web_base("https://gitlab.example.com:8443/group/sub/repo.git").as_deref(), Some("https://gitlab.example.com:8443/group/sub/repo"));
        assert_eq!(web_base("/local/path"), None);
        let gh = "https://github.com/o/r";
        assert_eq!(web_url(gh, "main", false, "src/a b.rs", Some((3, 7))), "https://github.com/o/r/blob/main/src/a%20b.rs#L3-L7");
        assert_eq!(web_url(gh, "feat/x", false, "a.rs", Some((3, 3))), "https://github.com/o/r/blob/feat/x/a.rs#L3");
        assert_eq!(web_url("https://gitlab.com/o/r", "main", false, "a.rs", Some((3, 7))), "https://gitlab.com/o/r/-/blob/main/a.rs#L3-7");
        assert_eq!(web_url("https://bitbucket.org/o/r", "abc", true, "a.rs", Some((3, 7))), "https://bitbucket.org/o/r/src/abc/a.rs#lines-3:7");
        assert_eq!(web_url("https://codeberg.org/o/r", "abc", true, "a.rs", None), "https://codeberg.org/o/r/src/commit/abc/a.rs");
    }

    use super::*;
    struct Repo(PathBuf);
    impl Repo {
        fn new() -> Self {
            // The clock is too coarse to tell tests started together apart.
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "chat-git-{}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&root).unwrap();
            run(&root, &["init", "-q"]).unwrap();
            run(&root, &["config", "user.name", "Test"]).unwrap();
            run(&root, &["config", "user.email", "test@example.com"]).unwrap();
            run(&root, &["config", "commit.gpgsign", "false"]).unwrap();
            // Git for Windows checks out with CRLF by default; the tests compare text as written.
            run(&root, &["config", "core.autocrlf", "false"]).unwrap();
            Self(root)
        }
        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.0.join(name), text).unwrap();
        }
        fn stage(&self, name: &str) {
            operate(&self.0, Operation::Stage(vec![name.into()])).unwrap();
        }
        fn commit(&self) {
            operate(&self.0, Operation::Commit("test".into())).unwrap();
        }
    }
    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn branch_names() {
        for ok in ["main", "feat/x", "fix-1.2", "a@b"] {
            assert!(valid_branch_name(ok), "{ok}");
        }
        for bad in ["", "@", "-x", "a b", "a..b", "a~1", "a:b", "x.lock", "a/.b", "a//b", "a/", "/a", "a.", "a@{1}"] {
            assert!(!valid_branch_name(bad), "{bad}");
        }
    }
    #[test]
    fn switches_and_creates_branches() {
        let r = Repo::new();
        r.write("a", "one\n");
        r.stage("a");
        r.commit();
        let first = snapshot(&r.0).unwrap().branch;
        operate(&r.0, Operation::CreateBranch("feat/new".into())).unwrap();
        let snap = snapshot(&r.0).unwrap();
        assert_eq!(snap.branch, "feat/new");
        assert!(snap.local_branches.contains(&first) && snap.local_branches.contains(&"feat/new".to_string()));
        assert!(operate(&r.0, Operation::CreateBranch("feat/new".into())).is_err(), "already exists");
        assert!(operate(&r.0, Operation::CreateBranch("bad name".into())).is_err());
        // Uncommitted changes come along.
        r.write("a", "two\n");
        operate(&r.0, Operation::Switch(first.clone())).unwrap();
        let snap = snapshot(&r.0).unwrap();
        assert_eq!(snap.branch, first);
        assert_eq!(snap.entries.len(), 1);
        assert!(operate(&r.0, Operation::Switch("--orphan".into())).is_err(), "a name is never a flag");
    }
    #[test]
    fn reads_history_with_refs_and_a_commits_files() {
        let r = Repo::new();
        assert!(log(&r.0, 10, None).unwrap().is_empty(), "no commits yet");
        r.write("a", "one\n");
        r.stage("a");
        r.commit();
        r.write("a", "one\ntwo\n");
        r.write("b", "new\n");
        r.stage("a");
        r.stage("b");
        operate(&r.0, Operation::Commit("second\n\nbody here".into())).unwrap();
        run(&r.0, &["tag", "v1"]).unwrap();
        let commits = log(&r.0, 10, None).unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].email, "test@example.com");
        // A branch made at the root has only the root in its history.
        run(&r.0, &["branch", "old", &commits[1].sha]).unwrap();
        let branches = branches(&r.0).unwrap();
        assert!(branches.contains(&"old".to_string()) && branches.len() == 2, "{branches:?}");
        let old = log(&r.0, 10, Some("old")).unwrap();
        assert_eq!(old.iter().map(|c| c.sha.clone()).collect::<Vec<_>>(), vec![commits[1].sha.clone()]);
        assert_eq!(commits[0].subject, "second");
        assert_eq!(commits[0].parents, vec![commits[1].sha.clone()]);
        assert!(commits[0].refs.iter().any(|r| r.kind == RefKind::Head));
        assert!(commits[0].refs.contains(&Ref { name: "v1".into(), kind: RefKind::Tag }));
        let detail = commit_detail(&r.0, &commits[0].sha).unwrap();
        assert_eq!((detail.subject(), detail.body()), ("second", "body here"));
        let paths: Vec<_> = detail.files.iter().map(|f| (f.path.clone(), f.status, f.stat)).collect();
        assert_eq!(paths, vec![(PathBuf::from("a"), b'M', Some((1, 0))), (PathBuf::from("b"), b'A', Some((1, 0)))]);
        match commit_diff(&r.0, &detail.sha, detail.parents.first().map(String::as_str), &detail.files[0]).unwrap() {
            Diff::Text { old, new } => assert_eq!((old.as_str(), new.as_str()), ("one\n", "one\ntwo\n")),
            other => panic!("expected text, got {other:?}"),
        }
        // The root commit diffs against nothing.
        let root = commit_detail(&r.0, &commits[1].sha).unwrap();
        assert_eq!(root.files.len(), 1);
        assert!(matches!(commit_diff(&r.0, &root.sha, None, &root.files[0]).unwrap(), Diff::Text { old, .. } if old.is_empty()));
    }
    #[test]
    fn reads_ref_decorations() {
        let refs = parse_refs("HEAD -> main, origin/main, origin/HEAD, tag: v1.2, feature");
        let kinds: Vec<_> = refs.iter().map(|r| (r.name.as_str(), r.kind)).collect();
        assert_eq!(kinds, vec![("main", RefKind::Head), ("origin/main", RefKind::Remote), ("v1.2", RefKind::Tag), ("feature", RefKind::Branch)]);
    }
    #[test]
    fn changes_for_message_prefers_what_is_staged() {
        let r = Repo::new();
        assert!(changes_for_message(&r.0, 1000).is_err(), "nothing to describe");
        r.write("new.txt", "hello\n");
        assert!(changes_for_message(&r.0, 1000).unwrap().contains("New files:\nnew.txt"));
        r.stage("new.txt");
        r.commit();
        r.write("new.txt", "changed\n");
        r.write("other.txt", "x\n");
        let all = changes_for_message(&r.0, 1000).unwrap();
        assert!(all.contains("+changed") && all.contains("other.txt"));
        r.stage("new.txt");
        let staged = changes_for_message(&r.0, 1000).unwrap();
        assert!(staged.contains("+changed") && !staged.contains("other.txt"));
        assert!(changes_for_message(&r.0, 10).unwrap().ends_with("(diff cut short)\n"));
    }
    #[test]
    fn partial_staging_and_commit_preserve_worktree() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        r.write("a", "index\n");
        r.stage("a");
        r.write("a", "worktree\n");
        let s = snapshot(&r.0).unwrap();
        let e = &s.entries[0];
        assert!(e.staged() && e.unstaged());
        assert_eq!((e.staged_stat, e.unstaged_stat), (Some((1, 1)), Some((1, 1))));
        let sides = |staged| match diff(&r.0, e, staged).unwrap() {
            Diff::Text { old, new } => (old, new),
            _ => panic!("expected text"),
        };
        assert_eq!(sides(true), ("base\n".into(), "index\n".into()));
        assert_eq!(sides(false), ("index\n".into(), "worktree\n".into()));
        r.commit();
        assert_eq!(
            std::fs::read_to_string(r.0.join("a")).unwrap(),
            "worktree\n"
        );
        assert!(!snapshot(&r.0).unwrap().entries[0].staged());
    }
    #[test]
    fn image_changes_keep_both_pictures() {
        let r = Repo::new();
        // The bytes only need to be told apart: the view decodes them later.
        std::fs::write(r.0.join("logo.png"), b"\x89PNG\0before").unwrap();
        r.stage("logo.png");
        r.commit();
        std::fs::write(r.0.join("logo.png"), b"\x89PNG\0after").unwrap();
        std::fs::write(r.0.join("new.webp"), b"RIFF\0new").unwrap();
        let s = snapshot(&r.0).unwrap();
        let sides = |name: &str| {
            let e = s.entries.iter().find(|e| e.path == Path::new(name)).unwrap();
            match diff(&r.0, e, false).unwrap() {
                Diff::Image { old, new } => (old.map(|i| i.bytes.clone()), new.map(|i| (i.format, i.bytes.clone()))),
                other => panic!("expected an image, got {other:?}"),
            }
        };
        assert_eq!(sides("logo.png"), (Some(b"\x89PNG\0before".to_vec()), Some((gpui::ImageFormat::Png, b"\x89PNG\0after".to_vec()))));
        assert_eq!(sides("new.webp"), (None, Some((gpui::ImageFormat::Webp, b"RIFF\0new".to_vec()))));
    }
    #[test]
    fn unborn_unstage_literal_paths_and_rename() {
        let r = Repo::new();
        // Pathspec magic and glob characters, taken literally. Windows allows
        // no `:`, `*` or newline in a name, but brackets are a glob too.
        let name = if cfg!(windows) { "[a] (glob) space file" } else { ":(glob)* space\nfile" };
        r.write(name, "hello\n");
        r.write("other", "untouched\n");
        r.stage(name);
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.entries.iter().filter(|e| e.staged()).count(), 1);
        r.write(name, "edited after staging\n");
        operate(&r.0, Operation::Unstage(vec![name.into()])).unwrap();
        assert_eq!(
            std::fs::read_to_string(r.0.join(name)).unwrap(),
            "edited after staging\n"
        );
        assert!(snapshot(&r.0).unwrap().entries.iter().all(|e| !e.staged()));
        r.stage(name);
        r.commit();
        std::fs::rename(r.0.join(name), r.0.join("renamed")).unwrap();
        operate(&r.0, Operation::Stage(vec![name.into(), "renamed".into()])).unwrap();
        let s = snapshot(&r.0).unwrap();
        let e = s
            .entries
            .iter()
            .find(|e| e.path == Path::new("renamed"))
            .unwrap();
        assert_eq!(e.original.as_deref(), Some(Path::new(name)));
        r.write("renamed", "further edits\n");
        operate(&r.0, Operation::Stage(e.stage_paths())).unwrap();
        assert_eq!(
            std::fs::read_to_string(r.0.join("renamed")).unwrap(),
            "further edits\n"
        );
        operate(&r.0, Operation::Unstage(e.paths())).unwrap();
        assert!(snapshot(&r.0).unwrap().entries.iter().all(|e| !e.staged()));
    }
    #[test]
    fn deleted_and_binary_diffs() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        std::fs::remove_file(r.0.join("a")).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(matches!(diff(&r.0, &s.entries[0], false).unwrap(), Diff::Text { old, new } if old == "base\n" && new.is_empty()));
        std::fs::write(r.0.join("binary"), [0, 1, 2]).unwrap();
        let s = snapshot(&r.0).unwrap();
        let e = s
            .entries
            .iter()
            .find(|e| e.path == Path::new("binary"))
            .unwrap();
        assert!(matches!(diff(&r.0, e, false).unwrap(), Diff::Binary));
        assert_eq!(e.unstaged_stat, None);
    }
    #[test]
    fn stats_before_the_first_commit_and_for_untracked_files() {
        let r = Repo::new();
        r.write("staged", "one\ntwo\n");
        r.stage("staged");
        r.write("loose", "a\nb\nc");
        let s = snapshot(&r.0).unwrap();
        let entry = |name: &str| s.entries.iter().find(|e| e.path == Path::new(name)).unwrap();
        assert_eq!(entry("staged").staged_stat, Some((2, 0)));
        assert_eq!(entry("loose").unstaged_stat, Some((3, 0)));
    }
    #[test]
    fn branch_unborn_named_and_detached() {
        let r = Repo::new();
        run(&r.0, &["checkout", "-q", "-b", "topic"]).unwrap();
        assert_eq!(snapshot(&r.0).unwrap().branch, "topic");
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        assert_eq!(snapshot(&r.0).unwrap().branch, "topic");
        run(&r.0, &["checkout", "-q", "--detach"]).unwrap();
        let short = run(&r.0, &["rev-parse", "--short=7", "HEAD"]).unwrap();
        assert_eq!(snapshot(&r.0).unwrap().branch.as_bytes(), short.trim_ascii());
        let s = snapshot(&r.0).unwrap();
        assert!(s.git_dir.ends_with(".git"));
    }
    #[test]
    fn discard_unstaged_keeps_what_is_staged() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.write("gone", "kept\n");
        r.stage("a");
        r.stage("gone");
        r.commit();
        r.write("a", "index\n");
        r.stage("a");
        r.write("a", "worktree\n");
        std::fs::remove_file(r.0.join("gone")).unwrap();
        r.write("new", "untracked\n");
        let s = snapshot(&r.0).unwrap();
        let unstaged: Vec<Entry> = s.entries.iter().filter(|e| e.unstaged()).cloned().collect();
        operate(&r.0, Operation::Discard { entries: unstaged, staged: false }).unwrap();
        assert_eq!(std::fs::read_to_string(r.0.join("a")).unwrap(), "index\n");
        assert_eq!(std::fs::read_to_string(r.0.join("gone")).unwrap(), "kept\n");
        assert!(!r.0.join("new").exists());
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.entries.len(), 1);
        assert!(s.entries[0].staged() && !s.entries[0].unstaged());
    }
    #[test]
    fn discard_staged_goes_back_to_head() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.write("old", "moved\n");
        r.stage("a");
        r.stage("old");
        r.commit();
        r.write("a", "index\n");
        r.stage("a");
        r.write("a", "worktree\n");
        r.write("added", "new\n");
        r.stage("added");
        std::fs::rename(r.0.join("old"), r.0.join("renamed")).unwrap();
        operate(&r.0, Operation::Stage(vec!["old".into(), "renamed".into()])).unwrap();
        let s = snapshot(&r.0).unwrap();
        let staged: Vec<Entry> = s.entries.iter().filter(|e| e.staged()).cloned().collect();
        assert_eq!(staged.len(), 3);
        operate(&r.0, Operation::Discard { entries: staged, staged: true }).unwrap();
        assert_eq!(std::fs::read_to_string(r.0.join("a")).unwrap(), "base\n");
        assert_eq!(std::fs::read_to_string(r.0.join("old")).unwrap(), "moved\n");
        assert!(!r.0.join("renamed").exists() && !r.0.join("added").exists());
        assert!(snapshot(&r.0).unwrap().entries.is_empty());
    }
    #[test]
    fn discard_before_the_first_commit() {
        let r = Repo::new();
        r.write("a", "new\n");
        r.stage("a");
        let s = snapshot(&r.0).unwrap();
        operate(&r.0, Operation::Discard { entries: s.entries.clone(), staged: true }).unwrap();
        assert!(!r.0.join("a").exists());
        assert!(snapshot(&r.0).unwrap().entries.is_empty());
    }
    #[test]
    fn amend_folds_staged_changes_into_the_last_commit() {
        let r = Repo::new();
        r.write("a", "one\n");
        r.stage("a");
        r.commit();
        r.write("b", "two\n");
        r.stage("b");
        operate(&r.0, Operation::Amend { message: "better message".into(), drop: Vec::new() }).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(s.entries.is_empty());
        assert_eq!(s.last_commit.unwrap().message, "better message");
        assert_eq!(run(&r.0, &["rev-list", "--count", "HEAD"]).unwrap().trim_ascii(), b"1");
        assert!(operate(&r.0, Operation::Amend { message: "  ".into(), drop: Vec::new() }).is_err());
    }
    #[test]
    fn amend_drops_files_back_to_the_working_tree() {
        let r = Repo::new();
        r.write("a", "one\n");
        r.write("gone", "kept\n");
        r.stage("a");
        r.stage("gone");
        r.commit();
        r.write("a", "two\n");
        r.write("b", "new\n");
        std::fs::remove_file(r.0.join("gone")).unwrap();
        operate(&r.0, Operation::Stage(vec!["a".into(), "b".into(), "gone".into()])).unwrap();
        r.commit();
        let files = snapshot(&r.0).unwrap().last_commit.unwrap().files;
        let names: Vec<_> = files.iter().map(|f| (f.path.to_string_lossy().into_owned(), f.status)).collect();
        assert_eq!(names, [("a".into(), b'M'), ("b".into(), b'A'), ("gone".into(), b'D')]);
        operate(&r.0, Operation::Amend { message: "only a".into(), drop: vec!["b".into(), "gone".into()] }).unwrap();
        let s = snapshot(&r.0).unwrap();
        let last = s.last_commit.unwrap();
        assert_eq!(last.files.len(), 1);
        assert_eq!(last.files[0].path, Path::new("a"));
        // Their changes are still there, now uncommitted.
        assert_eq!(std::fs::read_to_string(r.0.join("b")).unwrap(), "new\n");
        assert!(s.entries.iter().any(|e| e.path == Path::new("b") && e.untracked()));
        assert!(s.entries.iter().any(|e| e.path == Path::new("gone") && e.worktree == b'D' && !e.staged()));
    }
    #[test]
    fn a_failed_amend_keeps_the_commit_whole() {
        let r = Repo::new();
        r.write("a", "one\n");
        r.stage("a");
        r.commit();
        // Dropping the only file would leave the commit empty.
        assert!(operate(&r.0, Operation::Amend { message: "x".into(), drop: vec!["a".into()] }).is_err());
        let s = snapshot(&r.0).unwrap();
        assert!(s.entries.is_empty());
        assert_eq!(s.last_commit.unwrap().files.len(), 1);
    }
    #[test]
    fn undo_commit_keeps_changes_staged() {
        let r = Repo::new();
        r.write("a", "one\n");
        r.stage("a");
        r.commit();
        assert_eq!(snapshot(&r.0).unwrap().last_commit.unwrap().has_parent, false);
        r.write("a", "two\n");
        r.stage("a");
        operate(&r.0, Operation::Commit("second\n\nbody".into())).unwrap();
        let last = snapshot(&r.0).unwrap().last_commit.unwrap();
        assert_eq!((last.subject(), last.has_parent), ("second", true));
        assert!(last.message.ends_with("body"));

        operate(&r.0, Operation::UndoCommit).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.last_commit.unwrap().subject(), "test");
        assert!(s.entries[0].staged());

        // Undoing the first commit leaves the branch empty and its file staged.
        operate(&r.0, Operation::UndoCommit).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(s.last_commit.is_none());
        assert!(s.entries[0].staged());
    }
    #[test]
    fn lists_worktrees_main_first() {
        let list = parse_worktrees(b"worktree /r\nHEAD abc\nbranch refs/heads/main\n\nworktree /r-side\nHEAD def\ndetached\n\n");
        assert_eq!(list, [Worktree { path: "/r".into(), branch: Some("main".into()) }, Worktree { path: "/r-side".into(), branch: None }]);
        let r = Repo::new();
        r.write("a", "x\n");
        r.stage("a");
        r.commit();
        run(&r.0, &["worktree", "add", "-q", "-b", "side", "side-tree"]).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.worktrees.len(), 2);
        assert_eq!(s.worktrees[1].branch.as_deref(), Some("side"));
    }
    #[test]
    fn marks_added_modified_and_removed_lines() {
        let marks = line_marks("a\nb\nc\nd\n", "a\nB\nc\nnew\n");
        assert_eq!(marks, [None, Some(Mark::Modified), None, Some(Mark::Modified)]);
        assert_eq!(line_marks("a\nb\nc\n", "a\nc\n"), [None, Some(Mark::RemovedAbove)]);
        assert_eq!(line_marks("a\nb\n", "a\n"), [Some(Mark::RemovedBelow)]);
        assert_eq!(line_marks("a\n", "a\nb\n"), [None, Some(Mark::Added)]);
    }

    #[test]
    fn hunks_hold_the_lines_they_replaced() {
        use super::{Hunk, line_hunks};
        assert_eq!(line_hunks("a\nb\nc\nd\n", "a\nB\nc\nnew\n"), [Hunk { new: 1..2, old: 1..2 }, Hunk { new: 3..4, old: 3..4 }]);
        let removed = line_hunks("a\nb\nc\n", "a\nc\n");
        assert_eq!(removed, [Hunk { new: 1..1, old: 1..2 }]);
        assert!(removed[0].marks(1, 2) && !removed[0].marks(0, 2));
        let end = line_hunks("a\nb\n", "a\n");
        assert_eq!(end, [Hunk { new: 1..1, old: 1..2 }]);
        assert!(end[0].marks(0, 1));
        assert_eq!(line_hunks("a\n", "a\nb\n"), [Hunk { new: 1..2, old: 1..1 }]);
    }
    #[test]
    fn file_info_blames_committed_and_uncommitted_lines() {
        let r = Repo::new();
        r.write("a", "one\ntwo\n");
        r.stage("a");
        r.commit();
        r.write("a", "one\nTWO\nthree\n");
        let info = file_info(&r.0.join("a")).unwrap();
        assert_eq!(info.marks, [None, Some(Mark::Modified), Some(Mark::Modified)]);
        let commit = |n: usize| &info.commits[info.blame[n].unwrap()];
        assert!(commit(0).committed());
        assert_eq!((commit(0).author.as_str(), commit(0).summary.as_str()), ("Test", "test"));
        assert!(!commit(1).committed() && !commit(2).committed());

        r.write("new", "x\n");
        let info = file_info(&r.0.join("new")).unwrap();
        assert_eq!(info.marks, [Some(Mark::Added)]);
        assert!(info.blame.is_empty());
    }
    #[test]
    fn blame_text_blames_given_contents() {
        let r = Repo::new();
        r.write("a", "one\ntwo\n");
        r.stage("a");
        r.commit();
        // Neither the file on disk nor HEAD: a diff's side, with a line of its own.
        r.write("a", "something else\n");
        let info = blame_text(&r.0.join("a"), "one\nnew\ntwo\n").unwrap();
        let commit = |n: usize| &info.commits[info.blame[n].unwrap()];
        assert_eq!(info.blame.len(), 3);
        assert!(commit(0).committed() && commit(2).committed());
        assert!(!commit(1).committed());
        // A deleted file's old side still blames, from its folder.
        std::fs::remove_file(r.0.join("a")).unwrap();
        assert!(blame_text(&r.0.join("a"), "one\ntwo\n").unwrap().commits[0].committed());
    }
    #[test]
    fn status_reads_upstream_and_ahead() {
        let status = parse_status(b"# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -0\0");
        assert_eq!((status.upstream.as_deref(), status.ahead), (Some("origin/main"), 2));
    }
    #[test]
    fn status_reads_behind() {
        let status = parse_status(b"# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -13\0");
        assert_eq!((status.ahead, status.behind), (2, 13));
    }
    #[test]
    fn status_reads_submodule_field() {
        let status = parse_status(b"# branch.oid abc\0# branch.head (detached)\x001 .M SCM. 160000 160000 160000 aaa aaa vendor/kit\x001 .M N... 100644 100644 100644 bbb bbb src/a b.rs\0");
        assert!(status.detached);
        let sub = status.entries[0].submodule.as_ref().unwrap();
        assert!(sub.modified && !sub.untracked);
        assert_eq!(status.entries[0].path, PathBuf::from("vendor/kit"));
        assert_eq!((status.entries[1].path.as_path(), status.entries[1].submodule.as_ref()), (Path::new("src/a b.rs"), None));
    }
    #[test]
    fn snapshot_reads_submodules() {
        let (parent, child) = (Repo::new(), Repo::new());
        child.write("a", "one\n");
        child.stage("a");
        child.commit();
        parent.write("top", "x\n");
        parent.stage("top");
        let added = Command::new("git")
            .args(["-c", "protocol.file.allow=always", "-C"])
            .arg(&parent.0)
            .args(["submodule", "add", "-q"])
            .arg(&child.0)
            .arg("kit")
            .output()
            .unwrap();
        assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
        parent.commit();
        let kit = Repo(parent.0.join("kit"));
        run(&kit.0, &["config", "user.name", "Test"]).unwrap();
        run(&kit.0, &["config", "user.email", "test@example.com"]).unwrap();
        run(&kit.0, &["config", "commit.gpgsign", "false"]).unwrap();
        let s = snapshot(&parent.0).unwrap();
        assert_eq!(s.submodules, vec![s.root.join("kit")]);
        assert!(s.entries.is_empty());
        // Two commits in the submodule and an edit: a pointer to stage, and changes inside.
        for text in ["two\n", "three\n"] {
            kit.write("a", text);
            kit.stage("a");
            kit.commit();
        }
        kit.write("a", "edited\n");
        let s = snapshot(&parent.0).unwrap();
        let entry = &s.entries[0];
        let sub = entry.submodule.as_ref().unwrap();
        assert_eq!((sub.ahead, sub.behind, sub.modified, sub.unstaged_commit), (2, 0, true, true));
        assert_eq!(sub.summary(), "2 new commits · changes inside");
        assert!(entry.can_stage() && entry.staged_stat.is_none());
        // Staged, the pointer is the index's: nothing more to stage, though the edit remains.
        parent.stage("kit");
        let s = snapshot(&parent.0).unwrap();
        assert!(!s.entries[0].submodule.as_ref().unwrap().unstaged_commit);
        assert!(s.entries[0].staged() && !s.entries[0].can_stage());
        // Discarding the staged pointer leaves the submodule's own files be.
        operate(&parent.0, Operation::Discard { entries: s.entries.clone(), staged: true }).unwrap();
        assert_eq!(std::fs::read_to_string(kit.0.join("a")).unwrap(), "edited\n");
        assert!(!snapshot(&parent.0).unwrap().entries[0].staged());
        // Detached at a branch's tip, as `git submodule update` leaves it: that branch is offered.
        run(&kit.0, &["checkout", "-q", "--detach"]).unwrap();
        let k = snapshot(&kit.0).unwrap();
        assert!(k.detached);
        assert_eq!(k.worktrees[0].path, k.root, "the main checkout is the submodule's folder, not its git directory");
        assert_eq!(k.head_branches.len(), 1);
        std::mem::forget(kit);
    }
    #[test]
    fn splits_and_settles_conflicts() {
        let text = "top\n<<<<<<< HEAD\nmine\n=======\ntheirs\n>>>>>>> origin/main\nmid\n<<<<<<< HEAD\na\n||||||| base\nold\n=======\nb\n>>>>>>> origin/main\nend\n";
        let pieces = conflict_pieces(text);
        let blocks: Vec<&ConflictBlock> = pieces.iter().filter_map(|p| if let ConflictPiece::Block(b) = p { Some(b) } else { None }).collect();
        assert_eq!(pieces.len(), 5);
        assert_eq!((blocks[0].current.as_str(), blocks[0].incoming.as_str()), ("mine\n", "theirs\n"));
        assert_eq!((blocks[0].current_name.as_str(), blocks[0].incoming_name.as_str()), ("HEAD", "origin/main"));
        assert_eq!((blocks[1].current.as_str(), blocks[1].incoming.as_str()), ("a\n", "b\n"), "the base isn't either side");
        let one = resolve_conflict(text, 0, blocks[0], Take::Incoming).unwrap();
        assert!(one.starts_with("top\ntheirs\nmid\n<<<<<<< HEAD\na\n"), "the other block stands");
        let both = resolve_conflict(&one, 0, blocks[1], Take::Both).unwrap();
        assert_eq!(both, "top\ntheirs\nmid\na\nb\nend\n");
        assert_eq!(resolve_conflict(&one, 0, blocks[0], Take::Current), None, "a block that changed isn't touched");
        // An unclosed block, or a line of equals signs, is only text.
        let loose = "a\n=======\n<<<<<<< HEAD\nb\n";
        assert_eq!(conflict_pieces(loose), vec![ConflictPiece::Text(loose.into())]);
    }
    /// A repository with a commit, pushed to a remote that a second clone
    /// has since pushed `theirs` to (as file `a`, or another when `None`).
    fn diverged(theirs: Option<&str>) -> (Repo, Repo) {
        let r = Repo::new();
        let remote = Repo::new();
        // Not bare, but pushed to as if it were: nothing looks at its working tree.
        run(&remote.0, &["config", "receive.denyCurrentBranch", "ignore"]).unwrap();
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        run(&r.0, &["remote", "add", "origin", remote.0.to_str().unwrap()]).unwrap();
        // Whatever this machine's own Git is set to.
        run(&r.0, &["config", "pull.rebase", "false"]).unwrap();
        operate(&r.0, Operation::Push).unwrap();
        let other = Repo::new();
        let branch = snapshot(&r.0).unwrap().branch;
        run(&other.0, &["remote", "add", "origin", remote.0.to_str().unwrap()]).unwrap();
        run(&other.0, &["fetch", "-q", "origin"]).unwrap();
        run(&other.0, &["switch", "-q", "-c", &branch, "--track", &format!("origin/{branch}")]).unwrap();
        match theirs {
            Some(text) => other.write("a", text),
            None => other.write("b", "theirs\n"),
        }
        other.stage(if theirs.is_some() { "a" } else { "b" });
        other.commit();
        operate(&other.0, Operation::Push).unwrap();
        drop(other);
        (r, remote)
    }
    #[test]
    fn pulls_what_a_fetch_found() {
        let (r, _remote) = diverged(None);
        assert_eq!(snapshot(&r.0).unwrap().behind, 0, "unknown until fetched");
        fetch_quietly(&r.0).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!((s.ahead, s.behind) == (0, 1) && s.can_pull() && !s.can_push());
        operate(&r.0, Operation::Pull { rebase: false }).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!((s.ahead, s.behind), (0, 0));
        assert!(r.0.join("b").exists());
    }
    #[test]
    fn syncs_diverged_branches() {
        for rebase in [false, true] {
            let (r, _remote) = diverged(None);
            r.write("c", "mine\n");
            r.stage("c");
            r.commit();
            operate(&r.0, Operation::Fetch).unwrap();
            let s = snapshot(&r.0).unwrap();
            assert_eq!((s.ahead, s.behind), (1, 1));
            if rebase {
                operate(&r.0, Operation::Pull { rebase: true }).unwrap();
                assert_eq!(snapshot(&r.0).unwrap().ahead, 1, "replayed on top, with no merge commit");
                operate(&r.0, Operation::Push).unwrap();
            } else {
                operate(&r.0, Operation::Sync).unwrap();
            }
            let s = snapshot(&r.0).unwrap();
            assert_eq!((s.ahead, s.behind, s.state), (0, 0, None));
        }
    }
    #[test]
    fn a_pull_stops_on_conflicts_to_settle() {
        for side in [Side::Current, Side::Incoming] {
            let (r, _remote) = diverged(Some("theirs\n"));
            r.write("a", "mine\n");
            r.stage("a");
            r.commit();
            let error = operate(&r.0, Operation::Pull { rebase: false }).unwrap_err();
            assert!(error.contains("CONFLICT"), "{error}");
            let s = snapshot(&r.0).unwrap();
            assert_eq!((s.state, s.conflicts(), conflicted(&r.0)), (Some(InProgress::Merge), 1, 1));
            let Diff::Conflict { text: Some(text) } = diff(&r.0, &s.entries[0], false).unwrap() else { panic!("a conflict") };
            assert!(text.contains("<<<<<<<"));
            operate(&r.0, Operation::TakeSide { paths: vec!["a".into()], side }).unwrap();
            assert_eq!(snapshot(&r.0).unwrap().conflicts(), 0);
            operate(&r.0, Operation::Continue(InProgress::Merge)).unwrap();
            let s = snapshot(&r.0).unwrap();
            assert_eq!((s.state, s.behind), (None, 0));
            assert_eq!(std::fs::read_to_string(r.0.join("a")).unwrap(), if side == Side::Current { "mine\n" } else { "theirs\n" });
        }
    }
    #[test]
    fn aborts_and_continues_a_rebase() {
        let (r, _remote) = diverged(Some("theirs\n"));
        r.write("a", "mine\n");
        r.stage("a");
        r.commit();
        assert!(operate(&r.0, Operation::Pull { rebase: true }).is_err());
        assert_eq!(snapshot(&r.0).unwrap().state, Some(InProgress::Rebase));
        operate(&r.0, Operation::Abort(InProgress::Rebase)).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!((s.state, s.ahead, s.behind), (None, 1, 1));
        assert_eq!(std::fs::read_to_string(r.0.join("a")).unwrap(), "mine\n");
        // In a rebase the commit being replayed is the incoming side.
        assert!(operate(&r.0, Operation::Pull { rebase: true }).is_err());
        operate(&r.0, Operation::TakeSide { paths: vec!["a".into()], side: Side::Incoming }).unwrap();
        operate(&r.0, Operation::Continue(InProgress::Rebase)).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!((s.state, s.ahead, s.behind), (None, 1, 0));
        assert_eq!(std::fs::read_to_string(r.0.join("a")).unwrap(), "mine\n");
        // Taking the upstream's side leaves the commit empty: it is skipped.
        let (r, _remote) = diverged(Some("theirs\n"));
        r.write("a", "mine\n");
        r.stage("a");
        r.commit();
        assert!(operate(&r.0, Operation::Pull { rebase: true }).is_err());
        operate(&r.0, Operation::TakeSide { paths: vec!["a".into()], side: Side::Current }).unwrap();
        operate(&r.0, Operation::Continue(InProgress::Rebase)).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!((s.state, s.ahead, s.behind), (None, 0, 0));
    }
    #[test]
    fn a_side_that_deleted_the_file_removes_it() {
        let (r, _remote) = diverged(Some("theirs\n"));
        run(&r.0, &["rm", "-q", "a"]).unwrap();
        r.commit();
        assert!(operate(&r.0, Operation::Pull { rebase: false }).is_err());
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.conflicts(), 1);
        assert!(matches!(diff(&r.0, &s.entries[0], false).unwrap(), Diff::Conflict { .. }));
        operate(&r.0, Operation::TakeSide { paths: vec!["a".into()], side: Side::Current }).unwrap();
        assert!(snapshot(&r.0).unwrap().conflicts() == 0 && !r.0.join("a").exists());
        operate(&r.0, Operation::Continue(InProgress::Merge)).unwrap();
        assert_eq!(snapshot(&r.0).unwrap().state, None);
    }
    #[test]
    fn parses_stash_list() {
        let out = b"stash@{0}\x1fOn main: half done\x1f2 minutes ago\nstash@{1}\x1fWIP on feature/x: 1a2b3c4 Fix it\x1f3 days ago\n";
        let stashes = parse_stashes(out);
        assert_eq!(stashes.len(), 2);
        assert_eq!((stashes[0].index, stashes[0].message.as_str(), stashes[0].branch.as_deref()), (0, "half done", Some("main")));
        assert_eq!((stashes[1].index, stashes[1].message.as_str(), stashes[1].branch.as_deref()), (1, "Fix it", Some("feature/x")));
        assert_eq!(stashes[1].when, "3 days ago");
    }
    #[test]
    fn stash_pop_apply_and_drop() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        r.write("a", "staged\n");
        r.stage("a");
        r.write("new", "untracked\n");
        operate(&r.0, Operation::Stash { staged_only: false }).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(s.entries.is_empty(), "everything, untracked files too, is put aside");
        assert_eq!(s.stashes.len(), 1);
        operate(&r.0, Operation::StashApply(0)).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.stashes.len(), 1, "apply keeps the stash");
        assert!(s.entries.iter().any(|e| e.path == Path::new("a") && e.staged()), "staged changes come back staged");
        assert!(s.entries.iter().any(|e| e.untracked()));
        // A different change, or Git, within the same second, makes the same stash commit and adds no entry.
        r.write("a", "second\n");
        operate(&r.0, Operation::Stash { staged_only: false }).unwrap();
        assert_eq!(snapshot(&r.0).unwrap().stashes.len(), 2);
        operate(&r.0, Operation::StashDrop(1)).unwrap();
        operate(&r.0, Operation::StashPop(0)).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(s.stashes.is_empty() && !s.entries.is_empty());
    }
    #[test]
    fn stash_staged_only_leaves_the_rest() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.write("b", "base\n");
        r.stage("a");
        r.stage("b");
        r.commit();
        r.write("a", "staged\n");
        r.stage("a");
        r.write("b", "unstaged\n");
        operate(&r.0, Operation::Stash { staged_only: true }).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.entries.len(), 1);
        assert_eq!(s.entries[0].path, Path::new("b"));
        assert_eq!(std::fs::read_to_string(r.0.join("a")).unwrap(), "base\n");
    }
}