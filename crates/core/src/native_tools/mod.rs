//! The tools Chat runs itself for a model it talks to directly: reading and
//! searching a project, changing its files, running a command in it.
//!
//! Nothing here knows which model asked, how it was reached or who is signed
//! in. A caller hands over the project it was opened for, a tool's name and
//! its arguments as the model wrote them; what comes back is an action that
//! has been checked and can be shown before it happens, and then its result.
//! A mode is a set of permission rules, as an agent is in OpenCode: what it
//! offers and what it will run come from the same rules, so a call a mode
//! refuses is refused here however it was asked for.
//!
//! A call goes in two steps. `check` reads its arguments, finds the paths
//! it names and says what it needs permission for, without opening any file
//! a rule might guard. Whoever drives the tools decides from that
//! (see [`permission`]), and only then is the call prepared and run.
use crate::agent::{FileDiff, Kind};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub mod app;
mod command;
mod edit;
pub mod mcp_tools;
mod patch;
mod paths;
pub mod permission;
mod read;
pub mod shell;
pub mod skills;
pub mod talk;
pub mod search;
mod web;

pub use command::stop_jobs;
pub use edit::{UNDONE, undo};
pub use paths::{Root, sensitive};
pub use skills::{Discovered, discover};
use permission::{Asking, Decision, Policy, Request};

/// The one namespace the tools are offered under.
pub const NAMESPACE: &str = "workspace";

/// How much a file read returns at most, and by default how many lines.
pub const READ_BYTES: usize = 64 * 1024;
pub const READ_LINES: u64 = 200;
/// A line longer than this is cut where it's shown.
pub const LINE_CHARS: usize = 2000;
/// A file larger than this isn't read whole to serve a slice of it.
pub const FILE_BYTES: u64 = 8 * 1024 * 1024;
/// How many entries a listing or a glob returns at once.
pub const PAGE: usize = 200;
/// How many lines a search returns.
pub const MATCHES: usize = 100;
/// How long a walk of the project may take.
pub const WALK: Duration = Duration::from_secs(10);
/// How much Git output is passed on.
pub const GIT_BYTES: usize = 48 * 1024;
/// The largest file a tool writes.
pub const WRITE_BYTES: usize = 1024 * 1024;
/// A command's time limit: what it gets unasked, and the most it may ask for.
pub const COMMAND_SECS: u64 = 120;
pub const COMMAND_MAX_SECS: u64 = 600;
/// How much of a command's output goes back to the model: the start, and the end.
pub const OUTPUT_HEAD: usize = 8 * 1024;
pub const OUTPUT_TAIL: usize = 16 * 1024;

/// What a session does in the project. A session with no project has no
/// mode: it has no tools at all, which is not one of these. Each mode is its
/// own permission rules, layered after the defaults and before the person's,
/// as OpenCode's agents are (`plugin/agent.ts`, `plugin/plan.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// Investigate and discuss: no edits, except plan files in its plans
    /// folder when the user asks for one.
    Plan,
    /// Read, edit and run commands, as the permission rules allow.
    Build,
    /// A subagent's role: search and read, run commands, change nothing.
    /// Never one of the modes a thread is offered.
    Explore,
}

impl Mode {
    /// The modes a thread can be in, in the order they are offered.
    pub const ALL: [Mode; 2] = [Mode::Build, Mode::Plan];

    pub fn id(self) -> &'static str {
        match self {
            Mode::Build => "build",
            Mode::Plan => "plan",
            Mode::Explore => "explore",
        }
    }
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.id() == id)
    }
    /// A mode as a thread saved it, now or under the names earlier builds
    /// had. What could edit still builds; what could only read, or do
    /// nothing, plans: nothing saved before gains the power to write.
    pub fn saved(id: &str) -> Option<Self> {
        match id {
            "code" => Some(Mode::Build),
            "explore" | "chat" => Some(Mode::Plan),
            id => Self::parse(id),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Mode::Build => "Build",
            Mode::Plan => "Plan",
            Mode::Explore => "Explore",
        }
    }
    /// What the mode does, as the composer's menu says it.
    pub fn detail(self) -> &'static str {
        match self {
            Mode::Build => "Executes tools based on your permission rules",
            Mode::Plan => "Explores and plans; doesn't edit the project",
            Mode::Explore => "Searches and reads; changes nothing",
        }
    }
    /// The mode's own rules: OpenCode's for its Build, Plan and Explore
    /// agents. `plans` is the folder Plan may write plan files in.
    pub fn rules(self, plans: Option<&Path>) -> Vec<permission::Rule> {
        use permission::{Effect, Rule};
        match self {
            Mode::Build => vec![Rule::new("question", "*", Effect::Allow)],
            Mode::Plan => {
                let mut rules = vec![Rule::new("question", "*", Effect::Allow), Rule::new("edit", "*", Effect::Deny)];
                if let Some(plans) = plans {
                    rules.push(Rule::new("edit", &format!("{}/*", plans.to_string_lossy()), Effect::Allow));
                }
                rules
            }
            Mode::Explore => {
                let mut rules = vec![Rule::new("*", "*", Effect::Deny)];
                for action in ["shell", "grep", "glob", "webfetch", "websearch", "read", "git", "command_output", "skill"] {
                    rules.push(Rule::new(action, "*", Effect::Allow));
                }
                rules.extend([
                    Rule::new("read", "*.env", Effect::Ask),
                    Rule::new("read", "*.env.*", Effect::Ask),
                    Rule::new("read", "*.env.example", Effect::Allow),
                    Rule::new("subagent", "*", Effect::Deny),
                    Rule::new("external_directory", "*", Effect::Allow),
                ]);
                rules
            }
        }
    }
}

/// What a tool does to the project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// Asked to stop: by the person, or because what allowed the work is gone.
/// Cheap to copy around; every long wait in a tool watches one.
#[derive(Clone)]
pub struct Cancel {
    flag: Arc<AtomicBool>,
    told: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Default for Cancel {
    fn default() -> Self {
        Self { flag: Arc::default(), told: Arc::new(tokio::sync::watch::channel(false).0) }
    }
}

impl Cancel {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.told.send_replace(true);
    }
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
    /// Returns once stopping has been asked for; at once if it already was.
    pub async fn cancelled(&self) {
        let mut told = self.told.subscribe();
        let _ = told.wait_for(|stop| *stop).await;
    }
}

/// The files open in an editor with changes that aren't on disk yet. A tool
/// reads and writes the disk, so it says when the two differ, and leaves a
/// file with unsaved edits alone.
pub trait Buffers: Send + Sync {
    fn unsaved(&self, path: &Path) -> bool;
}

/// The paths with unsaved edits, as whoever shows the editors keeps them:
/// each window says which of its own files have them.
#[derive(Clone, Default)]
pub struct Unsaved(Arc<std::sync::Mutex<std::collections::HashMap<u64, std::collections::HashSet<PathBuf>>>>);

impl Unsaved {
    /// `owner`'s unsaved files are now `paths`, and no others.
    pub fn set(&self, owner: u64, paths: impl IntoIterator<Item = PathBuf>) {
        let paths: std::collections::HashSet<PathBuf> = paths.into_iter().map(|p| std::fs::canonicalize(&p).unwrap_or(p)).collect();
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if paths.is_empty() {
            all.remove(&owner);
        } else {
            all.insert(owner, paths);
        }
    }
}

impl Buffers for Unsaved {
    fn unsaved(&self, path: &Path) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).values().any(|paths| paths.contains(path))
    }
}

/// The app's editors' unsaved files, across its windows.
pub fn unsaved() -> &'static Unsaved {
    static UNSAVED: std::sync::OnceLock<Unsaved> = std::sync::OnceLock::new();
    UNSAVED.get_or_init(Unsaved::default)
}

/// The project a session was opened for: the folders it may work in, and
/// nothing else. There is no home folder or "current folder" to fall back to.
#[derive(Clone)]
pub struct Workspace {
    /// The project's folders, the main one first, each as it really is on disk.
    pub roots: Vec<Root>,
    pub buffers: Option<Arc<dyn Buffers>>,
    /// The thread the work is for, set on commands as [`crate::agent::THREAD_ENV`].
    pub thread: Option<String>,
    /// The same thread as the app knows it, for the tools that ask the app about threads.
    pub thread_id: Option<usize>,
    /// What the project's permission rules and saved approvals are filed
    /// under: its key in the app, or its main folder.
    pub project: String,
    /// The folder Plan writes plan files in, when asked for one: Chat's
    /// own, outside the project, and one of the roots.
    pub plans: Option<PathBuf>,
    /// Where its MCP servers are configured; without it, it has none.
    pub mcp: Option<crate::mcp::Scope>,
    /// Git worktrees the thread works in, by the project folder each is of;
    /// each one a root of its own.
    pub worktrees: Vec<(PathBuf, PathBuf)>,
    /// Where those rules are kept. Without one only Chat's defaults apply,
    /// and nothing approved is remembered.
    pub permissions: Option<Arc<permission::Store>>,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workspace").field("roots", &self.roots).field("thread", &self.thread).finish()
    }
}

impl Workspace {
    /// The project at `primary`, with `extra` folders. `None` when the main
    /// folder isn't there: a session without a project has no tools.
    pub fn open(primary: &Path, extra: &[PathBuf]) -> Option<Self> {
        let roots = paths::roots(primary, extra)?;
        let project = roots[0].path.to_string_lossy().into_owned();
        Some(Self { roots, buffers: None, thread: None, thread_id: None, project, permissions: None, plans: None, mcp: None, worktrees: Vec::new() })
    }
    /// Give Plan a folder of its own for plan files, made if need be, as a root named `plans`.
    pub fn with_plans(mut self, dir: &Path) -> Self {
        if std::fs::create_dir_all(dir).is_err() {
            return self;
        }
        let Ok(path) = std::fs::canonicalize(dir) else { return self };
        if self.roots.iter().any(|root| root.path == path) {
            return self;
        }
        let mut id = "plans".to_string();
        let mut n = 2;
        while self.roots.iter().any(|root| root.id == id) {
            id = format!("plans-{n}");
            n += 1;
        }
        self.roots.push(Root { id, path: path.clone() });
        self.plans = Some(path);
        self
    }
    /// Work in `tree` for the project folder `folder`, as a root of its own;
    /// or, with `None`, in the folder itself again.
    pub fn with_worktree(mut self, folder: &Path, tree: Option<&Path>) -> Self {
        let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        if let Some(at) = self.worktrees.iter().position(|(f, _)| *f == folder) {
            let (_, old) = self.worktrees.remove(at);
            self.roots.retain(|root| root.path != old);
        }
        let Some(tree) = tree.and_then(|t| std::fs::canonicalize(t).ok()).filter(|t| t.is_dir()) else { return self };
        if self.roots.iter().any(|root| root.path == tree) {
            return self;
        }
        let base = self.roots.iter().find(|root| root.path == folder).map_or_else(|| "worktree".to_string(), |root| format!("{}-worktree", root.id));
        let mut id = base.clone();
        let mut n = 2;
        while self.roots.iter().any(|root| root.id == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        self.roots.push(Root { id, path: tree.clone() });
        self.worktrees.push((folder, tree));
        self
    }
    /// The worktree a call just switched to, when it was `set_worktree`: the folder, and the tree or none.
    pub fn switched(prepared: &Prepared) -> Option<(PathBuf, Option<PathBuf>)> {
        match &prepared.action {
            Action::App(crate::worktree_tool::Message::Worktree(report)) => Some((report.folder.clone(), report.worktree.clone())),
            _ => None,
        }
    }
    /// The plans folder's root, when there is one.
    pub fn plans_root(&self) -> Option<&Root> {
        self.plans.as_ref().and_then(|plans| self.roots.iter().find(|root| root.path == *plans))
    }
    /// The permission rules in force for this project right now, with no mode's own.
    pub fn policy(&self) -> Policy {
        self.permissions.as_ref().map_or_else(Policy::default, |store| store.policy(&self.project))
    }
    /// The permission rules in force for this project in `mode`.
    pub fn policy_in(&self, mode: Mode) -> Policy {
        let rules = mode.rules(self.plans.as_deref());
        let policy = match &self.permissions {
            Some(store) => store.policy_in(&self.project, mode.id(), &rules),
            None => Policy::layered(permission::Layers { mode: &rules, ..Default::default() }),
        };
        match (mode, &self.plans) {
            (Mode::Plan, Some(plans)) => policy.with_mode_reason(format!(
                "Plan mode doesn't edit the project. Plan files go in the `{}` root ({}), and only when the user asks for one. Tell the user \
                 they need to switch to Build to have changes made.",
                self.plans_root().map_or("plans", |root| root.id.as_str()),
                plans.display()
            )),
            (Mode::Plan, None) => policy.with_mode_reason("Plan mode doesn't edit the project. Tell the user they need to switch to Build to have changes made."),
            (Mode::Explore, _) => policy.with_mode_reason("A subagent exploring doesn't change anything or ask the user; report what you would have needed instead."),
            _ => policy,
        }
    }
    /// Whether the person has allowed web search, turned it off, or not been asked.
    pub fn websearch(&self) -> Option<bool> {
        self.permissions.as_ref().and_then(|store| store.websearch())
    }
    /// Keep the person's answer about web search, for every project.
    pub fn set_websearch(&self, allowed: bool) {
        if let Some(store) = &self.permissions {
            store.set_websearch(Some(allowed));
        }
    }
    /// Keep approvals for this project, so they aren't asked for again.
    pub fn grant(&self, grants: &[(String, String)]) {
        if let Some(store) = &self.permissions {
            store.grant(&self.project, grants);
        }
    }
    pub fn primary(&self) -> &Root {
        &self.roots[0]
    }
    fn unsaved(&self, path: &Path) -> bool {
        self.buffers.as_ref().is_some_and(|b| b.unsaved(path))
    }
}

/// How a call came out, as the model is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Error,
    /// The person said no, or a permission rule or the mode did.
    Denied,
    /// The file changed since it was read or the change was shown.
    Stale,
    Timeout,
    Cancelled,
    /// Not run, because an earlier call it may depend on didn't go through.
    Skipped,
    /// It may or may not have happened: the app closed while it ran.
    Unknown,
}

impl Status {
    pub fn id(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Error => "error",
            Status::Denied => "denied",
            Status::Stale => "stale",
            Status::Timeout => "timeout",
            Status::Cancelled => "cancelled",
            Status::Skipped => "skipped",
            Status::Unknown => "unknown",
        }
    }
}

/// What a call came to: what the model is told, and what the person is shown.
/// The two are kept apart, so a card can show more than the model is sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub status: Status,
    /// Pictures the result carries, as data URLs, for the model to look at.
    pub images: Vec<String>,
    /// The text sent back to the model: a small JSON object, bounded.
    pub model: String,
    /// What the tool's card shows, when it has something to show.
    pub shown: Option<String>,
    /// Whether the card reads as a success. A command that ran and failed is
    /// a useful answer to the model and a failure to look at.
    pub passed: bool,
}

impl Output {
    fn new(status: Status, mut body: Value, shown: Option<String>) -> Self {
        if let Some(object) = body.as_object_mut() {
            object.insert("status".into(), json!(status.id()));
        }
        Self { status, model: body.to_string(), shown, passed: status == Status::Ok, images: Vec::new() }
    }
    pub fn ok(body: Value) -> Self {
        Self::new(Status::Ok, body, None)
    }
    /// A call that didn't go through, with what to do about it.
    pub fn failed(status: Status, message: impl Into<String>) -> Self {
        let message = message.into();
        Self::new(status, json!({ "message": message }), Some(message))
    }
    pub fn error(message: impl Into<String>) -> Self {
        Self::failed(Status::Error, message)
    }
    /// A call a permission rule refused, with which rule, so the model can
    /// say why rather than look for a way around it.
    pub fn blocked(blocked: &permission::Blocked) -> Self {
        let message = format!("{} Do not attempt the same thing another way; tell the user what was blocked.", blocked.text());
        let mut body = json!({ "message": message, "blocked": { "action": blocked.action, "resource": blocked.resource } });
        if let Some((source, rule)) = &blocked.rule {
            body["blocked"]["rule"] = json!({ "action": rule.action, "resource": rule.resource, "effect": rule.effect.id(), "from": source.name() });
        }
        Self::new(Status::Denied, body, Some(blocked.text()))
    }
    fn shown(mut self, shown: impl Into<String>) -> Self {
        self.shown = Some(shown.into());
        self
    }
    /// The same, with what its card shows.
    pub fn with_shown(self, shown: impl Into<String>) -> Self {
        self.shown(shown)
    }
}

/// A call whose arguments have been read and whose paths have been found,
/// and nothing more: what it needs permission for is known, and no file a
/// rule might guard has been opened.
pub struct Checked {
    /// What the tool's card is headed.
    pub title: String,
    pub kind: Kind,
    /// Files it reads or touches.
    pub locations: Vec<PathBuf>,
    /// Everything the call needs permission for.
    pub requests: Vec<Request>,
    access: Access,
    stage: Stage,
    policy: Arc<Policy>,
}

enum Stage {
    /// Nothing more to work out before it can run.
    Ready { diffs: Vec<FileDiff>, action: Action },
    /// A change to a file that has yet to be read.
    Edit(edit::Draft),
    /// A patch whose files have yet to be read.
    Patch(patch::Draft),
}

impl Checked {
    fn new(title: String, kind: Kind, access: Access, locations: Vec<PathBuf>, requests: Vec<Request>, stage: Stage) -> Self {
        Self { title, kind, locations, requests, access, stage, policy: Arc::default() }
    }

    /// Whether running it changes anything, so that it is written down
    /// before it starts.
    pub fn mutates(&self) -> bool {
        self.access != Access::Read
    }

    /// What the rules say about it, as they stood when it was checked.
    pub fn decision(&self) -> Decision {
        self.policy.decide(&self.requests)
    }

    /// Whether the question has to come before the call is prepared:
    /// when it is about reading a file, preparing would read it.
    pub fn asks_first(&self, asking: &Asking) -> bool {
        asking.items.iter().any(|(action, _)| action == "read")
    }

    /// The question to put, saying exactly what a yes covers.
    pub fn question(&self, asking: &Asking) -> String {
        let list = |resources: &[String]| resources.iter().map(|r| format!("`{}`", clip(r, 160))).collect::<Vec<_>>().join(", ");
        let mut parts = Vec::new();
        for (action, resources) in &asking.items {
            parts.push(match action.as_str() {
                "shell" => format!("Run {}?", list(resources)),
                "edit" => format!("Change {}?", list(resources)),
                "read" => format!("Read {}?", list(resources)),
                "webfetch" => format!("Fetch {}?", list(resources)),
                "websearch" => format!("Search the web for {}?", list(resources)),
                // A tool with nothing narrower than itself to name, such as an MCP server's: by what it is.
                _ if resources.iter().all(|r| r == "*") => format!("Allow {}?", self.title),
                other => format!("Allow {other} on {}?", list(resources)),
            });
        }
        if let Some(why) = self.requests.iter().find_map(|r| r.unverifiable.as_deref()) {
            parts.push(format!("Chat couldn't check what this runs ({why}), so it asks this once."));
        }
        if !asking.save.is_empty() {
            let saved: Vec<String> = asking.save.iter().map(|(action, pattern)| format!("{action} `{pattern}`")).collect();
            parts.push(format!("“Allow always” saves {} for this project.", saved.join(", ")));
        }
        parts.join(" ")
    }

    /// Work out exactly what will happen: read the file a change is made
    /// to and make the change in memory, to show before it is made.
    pub async fn prepare(self, workspace: &Workspace) -> Result<Prepared, Output> {
        let Checked { title, kind, locations, stage, policy, access, .. } = self;
        let ready = |diffs, action| Prepared { title: title.clone(), kind, locations: locations.clone(), diffs, access, action, policy: policy.clone() };
        match stage {
            Stage::Ready { diffs, action } => Ok(ready(diffs, action)),
            Stage::Edit(draft) => {
                let workspace = workspace.clone();
                let drafted = tokio::task::spawn_blocking(move || draft.prepare(&workspace)).await;
                let (diffs, change) = drafted.unwrap_or_else(|_| Err(Output::error("The tool stopped unexpectedly while preparing the change.")))?;
                Ok(ready(diffs, Action::Edit(change)))
            }
            Stage::Patch(draft) => {
                let workspace = workspace.clone();
                let drafted = tokio::task::spawn_blocking(move || draft.prepare(&workspace)).await;
                let (diffs, plan) = drafted.unwrap_or_else(|_| Err(Output::error("The tool stopped unexpectedly while preparing the patch.")))?;
                Ok(ready(diffs, Action::Patch(plan)))
            }
        }
    }
}

/// A call that is ready to run: exactly this, on exactly these files. What
/// is approved is this value, not the model's text.
pub struct Prepared {
    /// What the tool's card is headed.
    pub title: String,
    pub kind: Kind,
    /// Files it reads or touches.
    pub locations: Vec<PathBuf>,
    /// The change it would make, whole, to show as it is made.
    pub diffs: Vec<FileDiff>,
    access: Access,
    action: Action,
    policy: Arc<Policy>,
}

enum Action {
    Read(read::Read),
    Edit(edit::Change),
    Patch(patch::Plan),
    Command(command::Run),
    /// Questions for the person, answered through whoever runs the tools.
    Ask(talk::Asked),
    /// The work's checklist, shown by whoever runs the tools.
    Todo(Vec<(crate::agent::Step, String)>),
    Fetch(web::Fetch),
    Skill { skill: skills::Skill, file: Option<PathBuf> },
    /// A read-only subagent, run by whoever runs the tools.
    Subagent { prompt: String, role: String },
    /// Part of a command's kept output.
    Log { log: String, start: u64, count: u64, pattern: Option<String> },
    /// End a command left running in the background.
    StopJob(String),
    /// Hold until a background command ends.
    Wait,
    /// Search the web.
    Search(String),
    /// A call the app answers: about other threads, or this one's name.
    App(crate::worktree_tool::Message),
    /// A tool of an MCP server's.
    Mcp { server: Arc<crate::mcp::Server>, tool: String, arguments: Value },
    McpResources(Vec<Arc<crate::mcp::Server>>),
    McpRead { server: Arc<crate::mcp::Server>, uri: String },
}

impl Prepared {
    /// Whether running it changes anything, so that it is written down
    /// before it starts. Apart from whether anyone is asked: an edit the
    /// rules allow unasked is written down first all the same.
    pub fn mutates(&self) -> bool {
        self.access != Access::Read
    }

    /// The questions it puts to the person, when it is a question. Whoever
    /// runs the tools puts them, and makes its result with [`Prepared::answered`].
    pub fn asking(&self) -> Option<&talk::Asked> {
        match &self.action {
            Action::Ask(asked) => Some(asked),
            _ => None,
        }
    }

    /// The result of a question, from the person's answers; `None` is a dismissal.
    pub fn answered(&self, replies: Option<Vec<(String, crate::agent::Reply)>>) -> Output {
        match &self.action {
            Action::Ask(asked) => asked.answered(replies),
            _ => Output::error("This call didn't ask anything."),
        }
    }

    /// The checklist it sets, when it is the work's checklist, for whoever runs the tools to show.
    pub fn plan(&self) -> Option<&[(crate::agent::Step, String)]> {
        match &self.action {
            Action::Todo(steps) => Some(steps),
            _ => None,
        }
    }

    /// The task it hands a subagent, and the subagent's role, when it starts one.
    /// Whether this is a web search, which the person is asked about once before the first.
    pub fn searching(&self) -> bool {
        matches!(self.action, Action::Search(_))
    }

    pub fn subagent(&self) -> Option<(&str, &str)> {
        match &self.action {
            Action::Subagent { prompt, role } => Some((prompt, role)),
            _ => None,
        }
    }

    /// Whether it may run at the same time as other calls like it: it only
    /// reads, and needs nobody.
    pub fn concurrent(&self) -> bool {
        matches!(self.action, Action::Read(_) | Action::Fetch(_) | Action::Search(_) | Action::Skill { .. } | Action::Log { .. })
    }

    /// Do it. `progress` is told what there is to show while it runs.
    pub async fn run(self, workspace: &Workspace, cancel: &Cancel, progress: &(dyn Fn(String) + Send + Sync)) -> Output {
        match self.action {
            Action::Read(read) => read.run(workspace, self.policy, cancel).await,
            Action::Edit(change) => change.apply(workspace).await,
            Action::Patch(plan) => plan.apply(workspace).await,
            Action::Command(run) => run.run(workspace, cancel, progress).await,
            Action::Ask(_) => Output::error("A question needs someone to answer it."),
            Action::Subagent { .. } => Output::error("A subagent needs a session to run in."),
            Action::Todo(steps) => talk::listed(&steps),
            Action::Fetch(fetch) => fetch.run(cancel).await,
            Action::Log { log, start, count, pattern } => command::read_log(workspace, &log, start, count, pattern.as_deref()),
            Action::StopJob(job) => command::stop_job(workspace, &job).await,
            Action::Wait => command::wait(workspace, cancel, command::WAIT_LIMIT).await,
            Action::Search(query) => match workspace.websearch() {
                Some(false) => search::off(),
                _ => search::run(&query, cancel).await,
            },
            Action::App(message) => app::run(message, cancel).await,
            Action::Mcp { server, tool, arguments } => {
                let called = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Output::failed(Status::Cancelled, "Stopped by the user before the MCP server answered."),
                    called = server.call(&tool, arguments) => called,
                };
                mcp_tools::answered(&server, &tool, called)
            }
            Action::McpResources(servers) => mcp_tools::list_resources(servers).await,
            Action::McpRead { server, uri } => mcp_tools::read_resource(server, uri).await,
            Action::Skill { skill, file } => {
                tokio::task::spawn_blocking(move || skills::load(&skill, file.as_deref())).await.unwrap_or_else(|_| Output::error("The skill couldn't be read."))
            }
        }
    }
}

/// One tool: its name and description as the model is given them, what it
/// does to the project, and the arguments it takes.
pub struct Spec {
    pub name: &'static str,
    /// The permission action it is checked as, and hidden by when wholly denied.
    pub action: &'static str,
    pub description: &'static str,
    pub access: Access,
    parameters: fn() -> Value,
}


const ROOT: &str = "Which project root, by id. null for the main one.";

fn object(properties: Value) -> Value {
    let required: Vec<&String> = properties.as_object().map(|o| o.keys().collect()).unwrap_or_default();
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

fn nullable(kind: &str, description: &str) -> Value {
    json!({ "type": [kind, "null"], "description": description })
}

fn required(kind: &str, description: &str) -> Value {
    json!({ "type": kind, "description": description })
}

/// Every tool there is, in the order they are offered.
pub static SPECS: &[Spec] = &[
    Spec {
        name: "read_file",
        action: "read",
        description: "Read a range of lines from a UTF-8 text file in the project. Lines are numbered from 1 and returned as `N: text`. \
                      Returns the file's revision, which edit_file needs, and next_start_line when there is more.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "path": required("string", "File path relative to the root."),
                "start_line": nullable("integer", "First line to return. null for 1."),
                "line_count": nullable("integer", "How many lines. null for 200; at most 2000."),
            }))
        },
    },
    Spec {
        name: "list_directory",
        action: "read",
        description: "List a directory's entries, sorted, with each one's type. At most 200 per call; pass next_cursor to continue.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "path": required("string", "Directory path relative to the root. \".\" for the root itself."),
                "cursor": nullable("string", "next_cursor from the previous call, or null."),
            }))
        },
    },
    Spec {
        name: "glob",
        action: "glob",
        description: "Find files by glob pattern (for example `src/**/*.rs` or `**/Cargo.toml`), skipping what the project's ignore files exclude. \
                      Sorted paths, at most 200 per call; pass next_cursor to continue.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "pattern": required("string", "Glob pattern relative to the root."),
                "cursor": nullable("string", "next_cursor from the previous call, or null."),
            }))
        },
    },
    Spec {
        name: "grep",
        action: "grep",
        description: "Search file contents under a path, skipping ignored and binary files. Returns up to 100 matching lines as path, line number and text. \
                      Case-sensitive. Narrow the path or glob when the result is truncated.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "path": required("string", "File or directory to search, relative to the root. \".\" for all of it."),
                "pattern": required("string", "What to search for."),
                "glob": nullable("string", "Only search files matching this glob, for example `*.rs`. null for every file."),
                "literal": required("boolean", "true to match the pattern as plain text, false to read it as a regular expression."),
            }))
        },
    },
    Spec {
        name: "git_status",
        action: "git",
        description: "Show the Git branch and the changed, staged and untracked files of a project root. Read-only.",
        access: Access::Read,
        parameters: || object(json!({ "root": nullable("string", ROOT) })),
    },
    Spec {
        name: "git_diff",
        action: "git",
        description: "Show a Git diff of a project root: unstaged changes, or staged ones. Read-only, and cut short when long.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "path": nullable("string", "Limit the diff to this file or directory, relative to the root. null for everything."),
                "staged": required("boolean", "true for staged changes, false for unstaged ones."),
            }))
        },
    },
    Spec {
        name: "edit_file",
        action: "edit",
        description: "Replace one exact piece of text in a file. Read the file first: expected_revision is the revision read_file returned, and \
                      old_text must appear in the file exactly once, so include enough surrounding lines to make it unique. \
                      The edit is applied at once unless a permission rule says to ask or refuses it.",
        access: Access::Write,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "path": required("string", "File path relative to the root."),
                "expected_revision": required("string", "The revision read_file returned for this file."),
                "old_text": required("string", "The exact text to replace, without line numbers."),
                "new_text": required("string", "What to put in its place."),
            }))
        },
    },
    Spec {
        name: "wait",
        action: "wait",
        description: "Pause until a background command you started finishes. Call it only when you have no other work. It returns as soon as one finishes, with how it ended and the end of its output, right away if nothing is running, or after about 4.5 minutes with what is still running; call it again to keep waiting.",
        access: Access::Read,
        parameters: || object(json!({})),
    },
    Spec {
        name: "stop_job",
        action: "job",
        description: "Stop a command run in the background, and whatever it started, by the job id run_command returned.",
        access: Access::Execute,
        parameters: || object(json!({ "job": required("string", "The job id, such as `job-2`.") })),
    },
    Spec {
        name: "write_file",
        action: "edit",
        description: "Write a whole file: replace an existing file's content, or create a new one. For an existing file, read it first and pass the \
                      revision read_file returned as expected_revision; pass null for a new file. Prefer edit_file or apply_patch for changing part of a file.",
        access: Access::Write,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "path": required("string", "File path relative to the root."),
                "expected_revision": nullable("string", "The revision read_file returned for this file; null when the file doesn't exist yet."),
                "content": required("string", "The whole new content of the file."),
            }))
        },
    },
    Spec {
        name: "apply_patch",
        action: "edit",
        description: "Change several files at once: add, update, move and delete. The patch is applied whole or not at all, after every hunk has \
                      been placed. Format:\n*** Begin Patch\n*** Add File: path\n+every line of the new file, prefixed with +\n*** Update File: path\n\
                      *** Move to: new/path (optional)\n@@ a line just above the change, to find it (optional)\n unchanged line (prefixed with a space)\n\
                      -removed line\n+added line\n*** Delete File: path\n*** End Patch\nPaths are relative to the root. Include a few unchanged lines around \
                      each change so it is found exactly.",
        access: Access::Write,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "patch": required("string", "The whole patch, from `*** Begin Patch` to `*** End Patch`."),
            }))
        },
    },
    Spec {
        name: "create_file",
        action: "edit",
        description: "Create a new text file with the given content. Fails if anything already exists at the path; use edit_file to change an existing file.",
        access: Access::Write,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "path": required("string", "Path of the new file, relative to the root."),
                "content": required("string", "The whole content of the new file."),
            }))
        },
    },
    Spec {
        name: "run_command",
        action: "shell",
        description: "Run one program in the project and return its exit code and output: tests, builds, formatters, Git, anything the task needs. \
                      Give the program and its arguments separately. Nothing is interpreted by a shell unless you run one: for pipes, `&&` or redirection, \
                      run `sh` with the arguments `-c` and the command line. No input can be typed into it. It runs at once unless a permission rule \
                      says to ask or refuses it. Prefer the file tools for reading and editing files. For a dev server, a watcher or anything \
                      that doesn't end by itself, set `background`: it answers at once with a job id, keeps running between turns until stop_job \
                      or Chat quits, and command_output reads what it prints; wait holds until one ends.",
        access: Access::Execute,
        parameters: || {
            object(json!({
                "root": nullable("string", ROOT),
                "cwd": required("string", "Directory to run in, relative to the root. \".\" for the root itself."),
                "program": required("string", "The program to run, for example `cargo`."),
                "args": { "type": "array", "items": { "type": "string" }, "description": "Its arguments, one per item." },
                "timeout_seconds": nullable("integer", "Stop it after this many seconds. null for 120; at most 600. Not for a background command."),
                "background": nullable("boolean", "true to leave it running (a dev server, a watcher) and answer at once with a job id; null or false to wait for it."),
            }))
        },
    },
    Spec {
        name: "command_output",
        action: "command_output",
        description: "Read or search the whole output of a command whose result was cut short, by the log id run_command returned. Give a \
                      range of lines, or a regular expression to list the lines that match.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "log": required("string", "The log id run_command returned, such as `log-3`."),
                "start_line": nullable("integer", "First line to return. null for 1."),
                "line_count": nullable("integer", "How many lines. null for 200; at most 2000."),
                "pattern": nullable("string", "A regular expression: return the matching lines instead of a range. null for a range."),
            }))
        },
    },
];

/// Tools that are about the conversation and the web rather than the project.
pub static MORE: &[Spec] = &[
    Spec {
        name: "question",
        action: "question",
        description: "Ask the user one to four questions and wait for the answers: when a decision is theirs to make, or a requirement is unclear. \
                      Offer options when there are clear choices; set multiple to let several be picked, and custom to let them answer in their own words. \
                      With no options a question takes a typed answer. Don't use it to ask permission for actions: just do the work.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "questions": {
                    "type": "array",
                    "description": "The questions, in order.",
                    "items": object(json!({
                        "question": required("string", "The question, as a full sentence."),
                        "header": nullable("string", "A very short label for it, or null."),
                        "options": {
                            "type": "array",
                            "description": "The choices, or empty for a typed answer.",
                            "items": object(json!({
                                "label": required("string", "The choice, briefly."),
                                "description": nullable("string", "What choosing it means, or null."),
                            })),
                        },
                        "multiple": required("boolean", "true to let several options be picked."),
                        "custom": required("boolean", "true to let the user answer in their own words as well."),
                    })),
                },
            }))
        },
    },
    Spec {
        name: "todo",
        action: "todo",
        description: "Keep the task's checklist, shown to the user as your working plan. Use it for work of three or more steps. Send the whole \
                      list every time; it replaces the last one. Mark an item in_progress when you start it and completed as soon as it is done.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "todos": {
                    "type": "array",
                    "items": object(json!({
                        "content": required("string", "The step, briefly."),
                        "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"] },
                    })),
                },
            }))
        },
    },
    Spec {
        name: "webfetch",
        action: "webfetch",
        description: "Fetch a public web page (http or https) and return its text, with its final URL and title to cite. Pages on this machine or a \
                      private network aren't fetched. Use it for documentation and references the user points at or the task needs.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "url": required("string", "The page's full URL."),
                "format": nullable("string", "\"text\" (the default) for readable text, or \"html\" for the page's markup."),
                "timeout_seconds": nullable("integer", "Give up after this many seconds. null for 30; at most 120."),
            }))
        },
    },
    Spec {
        name: "websearch",
        action: "websearch",
        description: "Search the web for current information beyond what you know: releases, docs, errors, news. Returns each result's URL, \
                      title, date and an excerpt; cite the URLs you use, and read a page in full with webfetch. Only the query is sent.",
        access: Access::Read,
        parameters: || object(json!({ "query": required("string", "What to search for, as you'd type it into a search engine. Use this year for recent things.") })),
    },
    Spec {
        name: "subagent",
        action: "subagent",
        description: "Hand a self-contained investigation to a subagent with its own context, and get back its report: for example, find every \
                      place a function is used and how, or work out how a subsystem fits together. role \"explore\" reads and searches the project and \
                      changes nothing. It can't ask the user anything. Use it when the search would fill your own context; for a quick lookup, \
                      use the tools directly. Say exactly what to find and what to report.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "prompt": required("string", "The task: what to find out, and what the report should contain."),
                "role": { "type": "string", "enum": ["explore"], "description": "explore: read and search only." },
            }))
        },
    },
    Spec {
        name: "mcp_resources",
        action: "mcp_resource",
        description: "List the resources the user's MCP servers offer: documents, records and the like, by URI. Read one with mcp_read_resource.",
        access: Access::Read,
        parameters: || object(json!({ "server": nullable("string", "One server's name, or null for every server that has resources.") })),
    },
    Spec {
        name: "mcp_read_resource",
        action: "mcp_resource",
        description: "Read one resource of an MCP server's, by the URI mcp_resources listed.",
        access: Access::Read,
        parameters: || object(json!({ "server": required("string", "The server's name."), "uri": required("string", "The resource's URI.") })),
    },
    Spec {
        name: "skill",
        action: "skill",
        description: "Load one of the skills listed in your instructions, by name: its instructions for a kind of task, and the names of its other \
                      files. Pass one of those as `file` to read it.",
        access: Access::Read,
        parameters: || {
            object(json!({
                "name": required("string", "The skill's name, as listed."),
                "file": nullable("string", "A file of the skill's, by its path inside the skill's folder, or null for its instructions."),
            }))
        },
    },
];

/// Every tool there is, the project's and the rest. The app's thread tools
/// are apart: see [`app`].
pub fn all() -> impl Iterator<Item = &'static Spec> {
    SPECS.iter().chain(MORE)
}

/// What a tool by this name in this namespace does to the project, when
/// there is one: the workspace's own, or an MCP server's.
pub fn access_in(mcp: &[mcp_tools::Offered], namespace: Option<&str>, name: &str) -> Option<Access> {
    match namespace {
        None => access_of(name),
        Some(NAMESPACE) => access_of(name),
        Some(namespace) => mcp_tools::access(mcp, namespace, name),
    }
}

/// Read a call made in `namespace`: the workspace's, or an MCP server's.
pub async fn check_in(workspace: &Workspace, mode: Mode, mcp: &[mcp_tools::Offered], namespace: Option<&str>, name: &str, arguments: &str) -> Result<Checked, Output> {
    match namespace {
        None | Some(NAMESPACE) => check(workspace, mode, name, arguments).await,
        Some(namespace) => {
            let mut checked = mcp_tools::check(mcp, namespace, name, arguments)?;
            checked.policy = Arc::new(workspace.policy_in(mode));
            Ok(checked)
        }
    }
}

/// What a tool by this name does to the project, when there is one.
pub fn access_of(name: &str) -> Option<Access> {
    all().find(|spec| spec.name == name).map(|spec| spec.access).or_else(|| app::is_app_tool(name).then_some(Access::Read))
}

/// The tools the rules leave reachable: every one whose action isn't wholly denied.
pub fn specs(policy: &Policy) -> impl Iterator<Item = &'static Spec> {
    all().filter(move |spec| !policy.is_action_denied(spec.action))
}

/// The tools `mode` has under `policy`, as a request offers them: one
/// namespace holding strict functions. A tool there's nothing for here (no
/// skills to load) isn't offered.
pub fn definitions(mode: Mode, policy: &Policy, found: &Discovered) -> Vec<Value> {
    definitions_with(mode, policy, found, &[])
}

/// The same, with the MCP servers that are running: their resource tools,
/// when one has resources, and a namespace of tools for each.
pub fn definitions_with(mode: Mode, policy: &Policy, found: &Discovered, mcp: &[mcp_tools::Offered]) -> Vec<Value> {
    let resources = mcp.iter().any(|server| server.resources);
    let mut tools: Vec<Value> = specs(policy)
        .filter(|spec| spec.name != "skill" || !found.skills.is_empty())
        .filter(|spec| !spec.name.starts_with("mcp_") || resources)
        .map(|spec| json!({ "type": "function", "name": spec.name, "description": spec.description, "strict": true, "parameters": (spec.parameters)() }))
        .collect();
    // The app's thread tools, when there is an app to answer them.
    if found.app && !policy.is_action_denied("thread") {
        tools.extend(app::definitions());
    }
    let description = match mode {
        Mode::Build => "Read, search, edit and run commands in the project the user opened in Chat.",
        Mode::Plan => "Read, search, inspect and run commands in the project the user opened in Chat, to plan. Edits to the project are refused.",
        Mode::Explore => "Search, read and run commands in the project the user opened in Chat. Nothing here may change it.",
    };
    let room = mcp_tools::FUNCTIONS.saturating_sub(tools.len());
    let mut namespaces = vec![json!({ "type": "namespace", "name": NAMESPACE, "description": description, "tools": tools })];
    namespaces.extend(mcp_tools::definitions(mcp, policy, room).0);
    namespaces
}

/// What the model is told of MCP tools there was no room to offer alongside the workspace's own.
pub fn mcp_trimmed(mode: Mode, policy: &Policy, found: &Discovered, mcp: &[mcp_tools::Offered]) -> String {
    let own = definitions_with(mode, policy, found, &[])[0]["tools"].as_array().map_or(0, Vec::len);
    mcp_tools::trimmed_note(&mcp_tools::definitions(mcp, policy, mcp_tools::FUNCTIONS.saturating_sub(own)).1)
}

/// Read a call: its arguments, the paths it names and what it needs
/// permission for. `arguments` is the JSON the model wrote, read once here
/// into the tool's own arguments; a field it doesn't have is an error. An
/// `Err` is the call's answer: it never ran. Nothing a rule might guard is
/// opened here; that waits for [`Checked::prepare`].
pub async fn check(workspace: &Workspace, mode: Mode, name: &str, arguments: &str) -> Result<Checked, Output> {
    if app::is_app_tool(name) {
        let arguments: Value = serde_json::from_str(arguments).map_err(|e| Output::error(format!("The arguments are not valid JSON: {e}.")))?;
        let mut checked = app::check(workspace, name, arguments)?;
        checked.policy = Arc::new(workspace.policy_in(mode));
        return Ok(checked);
    }
    let Some(spec) = all().find(|spec| spec.name == name) else {
        return Err(Output::error(format!("There is no tool named `{name}`.")));
    };
    let arguments: Value = serde_json::from_str(arguments).map_err(|e| Output::error(format!("The arguments are not valid JSON: {e}.")))?;
    let workspace = workspace.clone();
    let name = spec.name;
    // Checking touches the disk, so it happens off the async threads.
    let checked = tokio::task::spawn_blocking(move || -> Result<Checked, Output> {
        let bad = |e: serde_json::Error| Output::error(format!("The arguments don't fit `{name}`: {e}."));
        let mut checked = match name {
            "read_file" => read::file(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "list_directory" => read::list(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "glob" => read::glob(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "grep" => read::grep(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "git_status" => read::git_status(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "git_diff" => read::git_diff(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "edit_file" => edit::edit(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "write_file" => edit::write(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "apply_patch" => patch::check(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "question" => talk::ask(serde_json::from_value(arguments).map_err(bad)?),
            "todo" => talk::todo(serde_json::from_value(arguments).map_err(bad)?),
            "webfetch" => web::check(serde_json::from_value(arguments).map_err(bad)?),
            "skill" => skills::skill(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "subagent" => talk::subagent(serde_json::from_value(arguments).map_err(bad)?),
            "mcp_resources" => mcp_tools::check_resources(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "mcp_read_resource" => mcp_tools::check_read(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "create_file" => edit::create(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "run_command" => command::check(&workspace, serde_json::from_value(arguments).map_err(bad)?),
            "command_output" => command::check_output(serde_json::from_value(arguments).map_err(bad)?),
            "stop_job" => command::check_stop(serde_json::from_value(arguments).map_err(bad)?),
            "websearch" => search::check(serde_json::from_value(arguments).map_err(bad)?),
            "wait" => command::check_wait(),
            _ => unreachable!("every spec has an arm"),
        }?;
        checked.policy = Arc::new(workspace.policy_in(mode));
        Ok(checked)
    })
    .await;
    checked.unwrap_or_else(|_| Err(Output::error("The tool stopped unexpectedly while checking the call.")))
}

/// A short hash of a file's bytes: what `read_file` reports and `edit_file`
/// expects back, so an edit is made to the file that was read.
pub fn revision(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(&Sha256::digest(bytes)[..8])
}

/// `text` cut to at most `max` bytes on a character boundary.
pub fn clip_text(text: &str, max: usize) -> &str {
    clip(text, max)
}

/// `text` cut to at most `max` bytes on a character boundary.
fn clip(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A folder of its own under the temp folder, gone when dropped.
    pub struct Project(pub PathBuf);
    impl Project {
        pub fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("chat-tools-{name}-{}-{}", std::process::id(), crate::model::now_ms()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(std::fs::canonicalize(dir).unwrap())
        }
        pub fn write(&self, path: &str, content: impl AsRef<[u8]>) -> PathBuf {
            let at = self.0.join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(&at, content).unwrap();
            at
        }
        pub fn read(&self, path: &str) -> String {
            std::fs::read_to_string(self.0.join(path)).unwrap()
        }
        pub fn workspace(&self) -> Workspace {
            Workspace::open(&self.0, &[]).unwrap()
        }
    }
    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Check, prepare and run a call, as when the rules allow it or the person said yes.
    pub async fn call(workspace: &Workspace, mode: Mode, name: &str, arguments: Value) -> Output {
        let checked = match check(workspace, mode, name, &arguments.to_string()).await {
            Ok(checked) => checked,
            Err(output) => return output,
        };
        if let Decision::Deny(blocked) = checked.decision() {
            return Output::blocked(&blocked);
        }
        match checked.prepare(workspace).await {
            Ok(prepared) => prepared.run(workspace, &Cancel::default(), &|_| {}).await,
            Err(output) => output,
        }
    }

    /// Check and prepare a call that is expected to go through.
    pub async fn ready(workspace: &Workspace, mode: Mode, name: &str, arguments: Value) -> Prepared {
        let checked = match check(workspace, mode, name, &arguments.to_string()).await {
            Ok(checked) => checked,
            Err(refused) => panic!("{name} wasn't checked: {}", refused.model),
        };
        match checked.prepare(workspace).await {
            Ok(prepared) => prepared,
            Err(refused) => panic!("{name} wasn't prepared: {}", refused.model),
        }
    }

    /// What became of a call that is expected to be refused before it runs.
    pub async fn refused(workspace: &Workspace, mode: Mode, name: &str, arguments: Value) -> Output {
        match check(workspace, mode, name, &arguments.to_string()).await {
            Err(refused) => refused,
            Ok(checked) => match checked.prepare(workspace).await {
                Err(refused) => refused,
                Ok(_) => panic!("{name} was prepared"),
            },
        }
    }

    /// A workspace whose rules are kept, in memory, with these for every project.
    pub fn with_rules(workspace: Workspace, rules: Vec<permission::Rule>) -> Workspace {
        let store = permission::Store::memory();
        store.set_rules(None, rules);
        Workspace { permissions: Some(store), ..workspace }
    }

    pub fn body(output: &Output) -> Value {
        serde_json::from_str(&output.model).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::{testing::*, *};

    #[test]
    fn a_mode_offers_exactly_what_it_may_do() {
        let project = testing::Project::new("offers");
        let workspace = project.workspace().with_plans(&project.0.join(".plans-for-test"));
        let names = |mode| specs(&workspace.policy_in(mode)).map(|s| s.name).collect::<Vec<_>>();
        // As in OpenCode, a tool is offered unless the rules deny its action wholly. Plan denies edits but
        // to its plans folder, so the edit tools stay on offer, and are refused at once elsewhere.
        assert_eq!(names(Mode::Plan).len(), all().count());
        assert_eq!(names(Mode::Build).len(), all().count());
        // Explore, a subagent's role, has only what looks.
        assert_eq!(
            names(Mode::Explore),
            ["read_file", "list_directory", "glob", "grep", "git_status", "git_diff", "run_command", "command_output", "webfetch", "websearch", "skill"]
        );
        // Turned off in Settings, web search isn't offered at all, whatever the rules say.
        let store = permission::Store::memory();
        store.set_rules(None, vec![permission::Rule::new("websearch", "*", permission::Effect::Allow)]);
        let off = Workspace { permissions: Some(store.clone()), ..project.workspace() };
        assert!(specs(&off.policy_in(Mode::Build)).any(|s| s.name == "websearch"));
        store.set_websearch(Some(false));
        assert!(!specs(&off.policy_in(Mode::Build)).any(|s| s.name == "websearch"));
        assert!(!specs(&off.policy_in(Mode::Explore)).any(|s| s.name == "websearch"));
        // Without a plans folder Plan's edits are wholly denied, and the edit tools aren't offered.
        let bare = project.workspace();
        let edits = |w: &Workspace| specs(&w.policy_in(Mode::Plan)).filter(|s| s.action == "edit").count();
        assert_eq!((edits(&bare), edits(&workspace)), (0, 4));
        // The skill tool is offered only when there is a skill to load.
        let policy = workspace.policy_in(Mode::Plan);
        let offered = |mode, found: &Discovered| {
            definitions(mode, &policy, found)[0]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        assert!(!offered(Mode::Plan, &Discovered::default()).contains(&"skill".to_string()));
        let one = Discovered { skills: vec![skills::Skill { name: "s".into(), description: String::new(), dir: PathBuf::new(), project: true }], ..Default::default() };
        assert!(offered(Mode::Plan, &one).contains(&"skill".to_string()));
        // Nothing offered says a person approves each action: the rules decide, and usually allow.
        for spec in all() {
            assert!(!spec.description.contains("decides whether") && !spec.description.contains("approve"), "{}", spec.name);
        }
        // One namespace of strict functions whose every property is required and nothing else is allowed, all the way down.
        fn strict(schema: &Value, at: &str) {
            if schema["type"] == "object" {
                assert_eq!(schema["additionalProperties"], json!(false), "{at}");
                let mut properties: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
                let mut required: Vec<&str> = schema["required"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
                properties.sort();
                required.sort();
                assert_eq!(properties, required, "{at}");
                for (name, property) in schema["properties"].as_object().unwrap() {
                    strict(property, &format!("{at}.{name}"));
                }
            }
            if schema["type"] == "array" {
                strict(&schema["items"], &format!("{at}[]"));
            }
        }
        for mode in Mode::ALL {
            let offered = definitions(mode, &workspace.policy_in(mode), &one);
            for tool in offered[0]["tools"].as_array().unwrap() {
                strict(&tool["parameters"], tool["name"].as_str().unwrap());
            }
        }
        for mode in Mode::ALL {
            let offered = definitions(mode, &workspace.policy_in(mode), &Discovered::default());
            assert_eq!((offered.len(), &offered[0]["type"], &offered[0]["name"]), (1, &json!("namespace"), &json!("workspace")));
            for tool in offered[0]["tools"].as_array().unwrap() {
                let parameters = &tool["parameters"];
                assert_eq!((&tool["type"], &tool["strict"], &parameters["additionalProperties"]), (&json!("function"), &json!(true), &json!(false)));
                let mut properties: Vec<&String> = parameters["properties"].as_object().unwrap().keys().collect();
                let mut required: Vec<&str> = parameters["required"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
                properties.sort();
                required.sort();
                assert_eq!(properties, required, "{}", tool["name"]);
            }
        }
    }

    #[test]
    fn there_are_two_modes_and_what_was_saved_under_older_names_never_gains_writes() {
        assert_eq!(Mode::ALL.map(|mode| (mode.id(), mode.name())), [("build", "Build"), ("plan", "Plan")]);
        assert_eq!((Mode::parse("build"), Mode::parse("plan")), (Some(Mode::Build), Some(Mode::Plan)));
        // The names earlier builds used aren't modes any more: they are only read on the way in.
        for old in ["code", "explore", "chat", "auto", ""] {
            assert_eq!(Mode::parse(old), None, "{old}");
        }
        assert_eq!(
            ["code", "explore", "chat", "build", "plan", "auto"].map(Mode::saved),
            [Some(Mode::Build), Some(Mode::Plan), Some(Mode::Plan), Some(Mode::Build), Some(Mode::Plan), None]
        );
        // Each mode is its own rules, OpenCode's: Plan's deny edits, Build's don't.
        assert!(Mode::Plan.rules(None).iter().any(|r| r.action == "edit" && r.effect == permission::Effect::Deny));
        assert!(!Mode::Build.rules(None).iter().any(|r| r.effect == permission::Effect::Deny));
        assert!(!Mode::ALL.contains(&Mode::Explore), "a subagent's role is never a thread's mode");
    }

    #[tokio::test]
    async fn a_call_the_mode_doesnt_offer_or_nobody_offers_never_runs() {
        let project = Project::new("policy");
        project.write("a.txt", "one\n");
        let workspace = project.workspace();
        // Plan edits nothing in the project, however the call is spelled: its rules refuse it, saying why.
        let planning = workspace.clone().with_plans(&project.0.join(".plans-for-test"));
        for (name, arguments) in [
            ("create_file", json!({"root": null, "path": "b.txt", "content": "x"})),
            ("edit_file", json!({"root": null, "path": "a.txt", "expected_revision": "x", "old_text": "one", "new_text": "two"})),
            ("apply_patch", json!({"root": null, "patch": "*** Begin Patch\n*** Add File: b.txt\n+x\n*** End Patch"})),
        ] {
            let refused = call(&planning, Mode::Plan, name, arguments).await;
            assert_eq!(refused.status, Status::Denied, "{name}");
            assert!(refused.model.contains("Plan mode doesn't edit the project") && refused.model.contains("`plans` root"), "{}", refused.model);
        }
        // A plan file, in Plan's own folder, is written.
        let plan = call(&planning, Mode::Plan, "create_file", json!({"root": "plans", "path": "next.md", "content": "1. Fix it\n"})).await;
        assert_eq!(plan.status, Status::Ok, "{}", plan.model);
        assert_eq!(std::fs::read_to_string(project.0.join(".plans-for-test/next.md")).unwrap(), "1. Fix it\n");
        for mode in Mode::ALL {
            assert!(check(&workspace, mode, "read_file", r#"{"root":null,"path":"a.txt","start_line":null,"line_count":null}"#).await.is_ok(), "{mode:?}");
        }
        assert!(!project.0.join("b.txt").exists() && project.read("a.txt") == "one\n");
        // A made-up tool, arguments that aren't JSON, and a field the tool doesn't have.
        let unknown = call(&workspace, Mode::Build, "delete_everything", json!({})).await;
        assert!(unknown.status == Status::Error && unknown.model.contains("no tool named"));
        let Err(garbled) = check(&workspace, Mode::Build, "read_file", "{\"path\": ").await else { panic!() };
        assert!(garbled.model.contains("not valid JSON"));
        let extra = call(&workspace, Mode::Build, "read_file", json!({"root": null, "path": "a.txt", "start_line": 1, "line_count": 1, "sudo": true})).await;
        assert!(extra.status == Status::Error && extra.model.contains("unknown field"), "{}", extra.model);
    }

    #[tokio::test]
    async fn stopping_is_heard_whenever_it_is_asked() {
        let cancel = Cancel::default();
        assert!(!cancel.is_cancelled());
        let waiting = tokio::spawn({
            let cancel = cancel.clone();
            async move { cancel.cancelled().await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished(), "nothing is heard before it is asked");
        assert!(tokio::time::timeout(Duration::from_millis(20), Cancel::default().cancelled()).await.is_err());
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), waiting).await.unwrap().unwrap();
        // Asked before anyone waited: still heard.
        tokio::time::timeout(Duration::from_secs(1), cancel.cancelled()).await.unwrap();
    }
}
