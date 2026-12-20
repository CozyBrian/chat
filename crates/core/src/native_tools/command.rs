//! Running one program in the project.
//!
//! The program runs as the person does: the folder it starts in is where it
//! begins, not a fence around it. What stands between a command and the
//! machine is the permission rules, so a command is read for what it really
//! runs before it is checked against them, as OpenCode's shell is
//! (`shell/permissions.ts`, see [`super::shell`]): a script handed to
//! `sh -c` is checked command by command, and a folder it changes to outside
//! the project is checked as `external_directory`. It gets no input, a time
//! limit, and an environment with the app's and other tools' secrets taken
//! out. Whatever it starts is in its process group and is stopped with it.
use super::{
    Access, Action, COMMAND_MAX_SECS, COMMAND_SECS, Cancel, Checked, OUTPUT_HEAD, OUTPUT_TAIL, Output, Stage, Status, Workspace,
    paths::Target,
    permission::Request,
    shell::{self, spelled as spell},
};
use crate::agent::Kind;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::VecDeque,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt;

/// How long a program gets to stop when asked, before it's killed.
const GRACE: Duration = Duration::from_millis(400);
/// How often what it has printed is shown while it runs.
const TICK: Duration = Duration::from_millis(120);
/// How much of what it has printed the card shows.
const SHOWN: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Args {
    root: Option<String>,
    cwd: String,
    program: String,
    #[serde(default)]
    args: Vec<String>,
    timeout_seconds: Option<u64>,
    /// Keep it running in the background and answer at once.
    #[serde(default)]
    background: Option<bool>,
}

/// A command that has been checked and not yet run.
pub(super) struct Run {
    folder: Target,
    program: String,
    args: Vec<String>,
    limit: Duration,
    background: bool,
}

/// The command as a person would type it, to read and to check.
fn spelled(program: &str, args: &[String]) -> String {
    spell(&std::iter::once(program.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>())
}

/// Where `word`, as a command in `folder` would take it, is on disk, when
/// that can be told from the word alone.
fn lexical(folder: &std::path::Path, word: &str) -> Option<std::path::PathBuf> {
    if word.is_empty() || word.starts_with('-') || word.contains(['*', '?', '$', '\0']) || word.starts_with('~') {
        return None;
    }
    let mut path = folder.to_path_buf();
    for part in std::path::Path::new(word).components() {
        match part {
            std::path::Component::Normal(name) => path.push(name),
            std::path::Component::ParentDir => {
                path.pop();
            }
            std::path::Component::CurDir => {}
            std::path::Component::RootDir | std::path::Component::Prefix(_) => path = std::path::PathBuf::from(part.as_os_str()),
        }
    }
    Some(path)
}

/// Everything running `argv` in `folder` needs permission for: each command
/// it runs, as `shell`, with what "Allow always" would save; and each folder
/// it changes to outside the project, as `external_directory`. A command that
/// can't be read is the whole command line, reaching any folder, with nothing
/// to save (OpenCode's `ShellPermissions.requests`).
fn requests(workspace: &Workspace, folder: &Target, argv: &[String], analysis: &shell::Analysis) -> Vec<Request> {
    if let Some(why) = analysis.opaque {
        return vec![
            Request::new("external_directory", vec!["*".into()]).saving(Vec::new()),
            Request { unverifiable: Some(why.to_string()), ..Request::new("shell", vec![spell(argv)]).saving(Vec::new()) },
        ];
    }
    let mut requests = Vec::new();
    let outside: Vec<String> = analysis
        .directories
        .iter()
        .filter_map(|dir| match dir.as_str() {
            "~" => std::env::var_os("HOME").map(std::path::PathBuf::from),
            dir => lexical(&folder.path, dir),
        })
        .map(|path| std::fs::canonicalize(&path).unwrap_or(path))
        .filter(|path| !workspace.roots.iter().any(|root| path.starts_with(&root.path)))
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if !outside.is_empty() {
        let save = outside.iter().map(|dir| format!("{dir}/*")).collect();
        requests.push(Request::new("external_directory", outside).saving(save));
    }
    let mut resources = Vec::new();
    let mut save = Some(Vec::new());
    for command in &analysis.commands {
        resources.push(spell(command));
        resources.extend(shell::spelled_bare(command));
        // One command with nothing narrow to save, and the whole is asked each time.
        save = save.zip(shell::save_pattern(command)).map(|(mut all, pattern)| {
            if !all.contains(&pattern) {
                all.push(pattern);
            }
            all
        });
    }
    resources.dedup();
    if !resources.is_empty() {
        requests.push(Request::new("shell", resources).saving(save.unwrap_or_default()));
    }
    requests
}

pub(super) fn check(workspace: &Workspace, args: Args) -> Result<Checked, Output> {
    let folder = workspace.existing(args.root.as_deref(), &args.cwd).map_err(Output::error)?;
    if !folder.path.is_dir() {
        return Err(Output::error(format!("`{}` is a file, not a directory to run in.", folder.shown)));
    }
    let program = args.program.trim().to_string();
    if program.is_empty() || program.contains('\0') || args.args.iter().any(|a| a.contains('\0')) {
        return Err(Output::error("Give the program to run, and its arguments as separate items."));
    }
    if program.contains(char::is_whitespace) && !std::path::Path::new(&program).exists() && !folder.path.join(&program).exists() {
        return Err(Output::error(
            "`program` is one program's name, not a command line. Put its arguments in `args`. For pipes or `&&`, run `sh` with the arguments `-c` and the \
             command line.",
        ));
    }
    let limit = args.timeout_seconds.unwrap_or(COMMAND_SECS).clamp(1, COMMAND_MAX_SECS);
    let argv: Vec<String> = std::iter::once(program.clone()).chain(args.args.iter().cloned()).collect();
    let analysis = shell::analyze(&argv);
    let line = spell(&argv);
    let requests = requests(workspace, &folder, &argv, &analysis);
    let background = args.background.unwrap_or(false);
    let action = Action::Command(Run { folder, program, args: args.args, limit: Duration::from_secs(limit), background });
    Ok(Checked::new(format!("Run {line}"), Kind::Execute, Access::Execute, Vec::new(), requests, Stage::Ready { diffs: Vec::new(), action }))
}

/// Whether a variable is one a program run for a model shouldn't inherit:
/// tokens and keys by their names, and the app's own.
fn secret(name: &str) -> bool {
    let name = name.to_uppercase();
    if matches!(name.as_str(), "SSH_AUTH_SOCK" | "GPG_TTY") {
        return false;
    }
    ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "APIKEY", "API_KEY", "PRIVATE_KEY", "ACCESS_KEY", "SESSION_KEY", "COOKIE", "AUTH"]
        .iter()
        .any(|word| name.contains(word))
        || name.ends_with("_KEY")
        || name.ends_with("_PAT")
        || ["CHAT_", "OPENAI_", "ANTHROPIC_", "CLAUDE_", "CODEX_"].iter().any(|prefix| name.starts_with(prefix))
}

/// What the program has printed: the start, the end, and how much there was.
/// Both of its streams go into the one record, in the order they arrived.
#[derive(Default)]
struct Printed {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: u64,
    /// All of it, up to a limit, for `command_output` to page through when
    /// what the model is sent leaves some out.
    full: Vec<u8>,
}

/// How much of one command's output is kept to page through, and how many
/// commands' are kept at once.
const LOG_BYTES: usize = 4 * 1024 * 1024;
const LOGS: usize = 16;

/// A command's whole output, kept for the thread that ran it.
struct Log {
    id: String,
    thread: Option<String>,
    project: String,
    text: String,
    /// It went past what is kept.
    cut: bool,
}

fn logs() -> &'static Mutex<VecDeque<Log>> {
    static LOGS_KEPT: std::sync::OnceLock<Mutex<VecDeque<Log>>> = std::sync::OnceLock::new();
    LOGS_KEPT.get_or_init(Mutex::default)
}

/// Keep a command's whole output, and say what to ask for it by.
fn keep_log(workspace: &Workspace, text: String, cut: bool) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = format!("log-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let mut kept = logs().lock().unwrap_or_else(|e| e.into_inner());
    kept.push_back(Log { id: id.clone(), thread: workspace.thread.clone(), project: workspace.project.clone(), text, cut });
    while kept.len() > LOGS {
        kept.pop_front();
    }
    id
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OutputArgs {
    log: String,
    start_line: Option<u64>,
    line_count: Option<u64>,
    pattern: Option<String>,
}

/// A command left running in the background: a server, a watcher.
struct Job {
    id: String,
    thread: Option<String>,
    project: String,
    command: String,
    group: i32,
    began: Instant,
    /// The last of what it printed.
    output: Arc<Mutex<String>>,
    /// How it ended, once it has.
    ended: Arc<Mutex<Option<String>>>,
}

/// How much of a background command's output is kept, the latest, and how
/// many may run at once for one thread.
const JOB_BYTES: usize = 4 * 1024 * 1024;
const JOBS_PER_THREAD: usize = 4;

fn jobs() -> &'static Mutex<Vec<Arc<Job>>> {
    static JOBS: std::sync::OnceLock<Mutex<Vec<Arc<Job>>>> = std::sync::OnceLock::new();
    JOBS.get_or_init(Mutex::default)
}

fn find_job(workspace: &Workspace, id: &str) -> Option<Arc<Job>> {
    jobs().lock().unwrap_or_else(|e| e.into_inner()).iter().find(|job| job.id == id && job.thread == workspace.thread && job.project == workspace.project).cloned()
}

fn signal_group(group: i32, signal: i32) {
    #[cfg(unix)]
    if group > 1 {
        // Safety: a plain system call on a process group a job created.
        unsafe { libc::killpg(group, signal) };
    }
}

/// The longest `wait` holds: under the five minutes a prompt stays cached.
pub(super) const WAIT_LIMIT: Duration = Duration::from_secs(270);
/// How much of a finished job's output `wait` hands back.
const WAIT_LINES: usize = 150;
const WAIT_BYTES: usize = 8_000;

fn ended(job: &Job) -> Option<String> {
    job.ended.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn elapsed(began: Instant) -> String {
    let seconds = began.elapsed().as_secs();
    if seconds < 60 { format!("{seconds}s") } else if seconds % 60 == 0 { format!("{}m", seconds / 60) } else { format!("{}m {}s", seconds / 60, seconds % 60) }
}

pub(super) fn check_wait() -> Result<Checked, Output> {
    let requests = vec![Request::new("wait", vec!["*".into()])];
    Ok(Checked::new("Wait for background commands".into(), Kind::Other, Access::Read, Vec::new(), requests, Stage::Ready { diffs: Vec::new(), action: Action::Wait }))
}

/// Hold until one of this thread's background commands ends, or Stop is
/// pressed, or about four and a half minutes pass, as OpenCode's `wait` does.
pub(super) async fn wait(workspace: &Workspace, cancel: &Cancel, limit: Duration) -> Output {
    let mine = || -> Vec<Arc<Job>> {
        jobs().lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|job| job.thread == workspace.thread && job.project == workspace.project).cloned().collect()
    };
    let running: Vec<Arc<Job>> = mine().into_iter().filter(|job| ended(job).is_none()).collect();
    if running.is_empty() {
        return Output::ok(json!({ "message": "Nothing is running in the background." })).shown("Nothing running in the background".to_string());
    }
    let began = Instant::now();
    let woke = loop {
        if running.iter().any(|job| ended(job).is_some()) {
            break "job";
        }
        if began.elapsed() >= limit {
            break "timeout";
        }
        tokio::select! {
            _ = cancel.cancelled() => return Output::failed(Status::Cancelled, "Stopped waiting."),
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    };
    let mut finished = Vec::new();
    let mut still = Vec::new();
    for job in &running {
        match ended(job) {
            Some(how) => {
                let text = job.output.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let lines: Vec<&str> = text.lines().collect();
                let tail = lines[lines.len().saturating_sub(WAIT_LINES)..].join("\n");
                let tail = if tail.len() > WAIT_BYTES {
                    let cut = (tail.len() - WAIT_BYTES..tail.len()).find(|i| tail.is_char_boundary(*i)).unwrap_or(tail.len());
                    tail[cut..].to_string()
                } else {
                    tail
                };
                let cut = tail.lines().count() < lines.len();
                let mut done = json!({ "job": job.id, "command": job.command, "ended": how, "output": tail, "ran_for": elapsed(job.began) });
                if cut {
                    done["note"] = json!(format!("Only the end is here. Read the rest with command_output and log \"{}\".", job.id));
                }
                finished.push(done);
            }
            None => still.push(json!({ "job": job.id, "command": job.command, "running_for": elapsed(job.began) })),
        }
    }
    let shown = match woke {
        "job" => finished.iter().map(|done| format!("{} {}", done["command"].as_str().unwrap_or_default(), done["ended"].as_str().unwrap_or_default())).collect::<Vec<_>>().join("\n"),
        _ => format!("Still running after {}", elapsed(began)),
    };
    let mut body = json!({ "finished": finished, "running": still });
    if woke == "timeout" {
        body["message"] = json!("Nothing finished yet. Call wait again to keep waiting, or carry on.");
    }
    Output::ok(body).shown(shown)
}

/// Stop every background command: the app is quitting.
pub fn stop_jobs() {
    for job in jobs().lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        if job.ended.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            #[cfg(unix)]
            signal_group(job.group, libc::SIGKILL);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StopArgs {
    job: String,
}

pub(super) fn check_stop(args: StopArgs) -> Result<Checked, Output> {
    let title = format!("Stop {}", args.job);
    let requests = vec![Request::new("job", vec![args.job.clone()])];
    Ok(Checked::new(title, Kind::Execute, Access::Execute, Vec::new(), requests, Stage::Ready { diffs: Vec::new(), action: Action::StopJob(args.job) }))
}

/// Stop a background command and whatever it started: asked first, then not asked.
pub(super) async fn stop_job(workspace: &Workspace, id: &str) -> Output {
    let Some(job) = find_job(workspace, id) else {
        return Output::error(format!("There is no background command `{id}` for this thread."));
    };
    if let Some(ended) = job.ended.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Output::ok(json!({ "job": id, "message": format!("It had already ended: {ended}.") }));
    }
    #[cfg(unix)]
    signal_group(job.group, libc::SIGTERM);
    for _ in 0..20 {
        if job.ended.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    #[cfg(unix)]
    signal_group(job.group, libc::SIGKILL);
    Output::ok(json!({ "job": id, "command": job.command, "message": "Stopped." })).shown(format!("Stopped {}", job.command))
}

pub(super) fn check_output(args: OutputArgs) -> Result<Checked, Output> {
    let title = match &args.pattern {
        Some(pattern) if !pattern.is_empty() => format!("Search {} for {}", args.log, super::clip(pattern, 60)),
        _ => format!("Read {}", args.log),
    };
    let action = Action::Log { log: args.log, start: args.start_line.unwrap_or(1).max(1), count: args.line_count.unwrap_or(200).clamp(1, 2000), pattern: args.pattern };
    Ok(Checked::new(title, Kind::Read, Access::Read, Vec::new(), vec![Request::new("command_output", vec!["*".into()])], Stage::Ready { diffs: Vec::new(), action }))
}

/// Lines of a kept log, or the lines that match a pattern. Only the thread
/// that ran the command, in the same project, can read it.
pub(super) fn read_log(workspace: &Workspace, id: &str, start: u64, count: u64, pattern: Option<&str>) -> Output {
    // A background command's output, as far as it has got.
    let job = find_job(workspace, id);
    let kept = logs().lock().unwrap_or_else(|e| e.into_inner());
    let job_text = job.as_ref().map(|job| job.output.lock().unwrap_or_else(|e| e.into_inner()).clone());
    let (text_all, cut) = match (&job_text, kept.iter().find(|log| log.id == id && log.thread == workspace.thread && log.project == workspace.project)) {
        (Some(text), _) => (text.as_str(), false),
        (None, Some(log)) => (log.text.as_str(), log.cut),
        (None, None) => {
            return Output::error(format!("There is no output `{id}` kept for this thread. Only the last {LOGS} commands' are kept, and none across a restart: run it again."));
        }
    };
    let lines: Vec<&str> = text_all.lines().collect();
    let total = lines.len() as u64;
    let (text, matched) = match pattern.filter(|p| !p.is_empty()) {
        Some(pattern) => {
            let Ok(matcher) = regex::Regex::new(pattern) else { return Output::error("The pattern isn't a valid regular expression.") };
            let found: Vec<String> = lines.iter().enumerate().filter(|(_, l)| matcher.is_match(l)).take(200).map(|(i, l)| format!("{}: {}", i + 1, super::clip(l, 500))).collect();
            let n = found.len();
            (found.join("\n"), Some(n))
        }
        None => {
            let shown: Vec<String> =
                lines.iter().enumerate().skip(start as usize - 1).take(count as usize).map(|(i, l)| format!("{}: {}", i + 1, super::clip(l, 500))).collect();
            (shown.join("\n"), None)
        }
    };
    let text = super::clip(&text, super::READ_BYTES).to_string();
    let end = (start + count - 1).min(total);
    let mut body = json!({ "log": id, "total_lines": total, "text": text, "kept_whole": !cut });
    if let Some(job) = &job {
        let ended = job.ended.lock().unwrap_or_else(|e| e.into_inner()).clone();
        body["running"] = json!(ended.is_none());
        body["ended"] = json!(ended);
        body["kept_whole"] = json!(text_all.len() < JOB_BYTES);
    }
    match matched {
        Some(n) => body["matches"] = json!(n),
        None => {
            body["start_line"] = json!(start);
            body["end_line"] = json!(end);
            body["next_start_line"] = if end < total { json!(end + 1) } else { json!(null) };
        }
    }
    Output::ok(body).shown(super::clip(&text, 4000).to_string())
}

impl Printed {
    fn take(&mut self, bytes: &[u8]) {
        self.total += bytes.len() as u64;
        let room = LOG_BYTES.saturating_sub(self.full.len()).min(bytes.len());
        self.full.extend_from_slice(&bytes[..room]);
        let room = OUTPUT_HEAD.saturating_sub(self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..room]);
        self.tail.extend(&bytes[room..]);
        let over = self.tail.len().saturating_sub(OUTPUT_TAIL.max(SHOWN));
        self.tail.drain(..over);
    }
    /// The last of it, for the card.
    fn latest(&self) -> String {
        let all: Vec<u8> = self.head.iter().chain(self.tail.iter()).copied().collect();
        let from = all.len().saturating_sub(SHOWN);
        let text = plain(&String::from_utf8_lossy(&all[from..]));
        if self.total as usize > all.len() - from { format!("…\n{text}") } else { text }
    }
    /// What the model is sent: the start and the end, and what was left out between.
    fn bounded(&self) -> (String, u64) {
        let tail: Vec<u8> = self.tail.iter().copied().skip(self.tail.len().saturating_sub(OUTPUT_TAIL)).collect();
        let omitted = self.total - (self.head.len() + tail.len()) as u64;
        let (head, tail) = (plain(&String::from_utf8_lossy(&self.head)), plain(&String::from_utf8_lossy(&tail)));
        match omitted {
            0 => (format!("{head}{tail}"), 0),
            n => (format!("{head}\n… [{n} bytes of output omitted] …\n{tail}"), n),
        }
    }
}

/// Terminal output as text to read: colours and cursor movement taken out,
/// and a line that was redrawn in place shown as the lines it was.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters, then one final letter.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to a bell or the string terminator.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The program's process group, stopped for good when this goes: a run that
/// is dropped half-way leaves nothing behind.
struct Group(i32);

impl Group {
    fn signal(&self, signal: i32) {
        #[cfg(unix)]
        if self.0 > 1 {
            // Safety: a plain system call on a process group this run created.
            unsafe { libc::killpg(self.0, signal) };
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.signal(libc::SIGKILL);
    }
}

impl Run {
    pub(super) async fn run(self, workspace: &Workspace, cancel: &Cancel, progress: &(dyn Fn(String) + Send + Sync)) -> Output {
        // The folder is found again: time has passed since it was checked.
        if !std::fs::canonicalize(&self.folder.path).is_ok_and(|now| now == self.folder.path && now.is_dir()) {
            return Output::failed(Status::Stale, format!("`{}` is no longer the folder the command was shown for. Nothing was run.", self.folder.shown));
        }
        if self.background {
            return self.start_job(workspace).await;
        }
        let mut command = self.command(workspace).await;
        command.kill_on_drop(true);
        let began = Instant::now();
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Output::error(format!("`{}` was not found. It must be a program on the PATH or a path to one.", self.program));
            }
            Err(e) => return Output::error(format!("`{}` couldn't be started: {}.", self.program, e.kind())),
        };
        self.watch(workspace, cancel, progress, began, &mut child).await
    }

    /// Start the command and leave it running: what it prints is kept for
    /// `command_output`, and `stop_job` ends it, as quitting Chat does.
    async fn start_job(self, workspace: &Workspace) -> Output {
        let running = jobs().lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|job| job.thread == workspace.thread && job.ended.lock().unwrap_or_else(|e| e.into_inner()).is_none()).count();
        if running >= JOBS_PER_THREAD {
            return Output::error(format!("This thread already has {running} commands running in the background. Stop one with stop_job first."));
        }
        let mut command = self.command(workspace).await;
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Output::error(format!("`{}` was not found. It must be a program on the PATH or a path to one.", self.program)),
            Err(e) => return Output::error(format!("`{}` couldn't be started: {}.", self.program, e.kind())),
        };
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = format!("job-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
        let job = Arc::new(Job {
            id: id.clone(),
            thread: workspace.thread.clone(),
            project: workspace.project.clone(),
            command: spelled(&self.program, &self.args),
            group: child.id().map_or(0, |pid| pid as i32),
            began: Instant::now(),
            output: Arc::default(),
            ended: Arc::default(),
        });
        for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>), child.stderr.take().map(|s| Box::new(s) as _)].into_iter().flatten() {
            let output = job.output.clone();
            tokio::spawn(async move {
                let mut stream = stream;
                let mut buffer = vec![0_u8; 16 * 1024];
                while let Ok(n) = stream.read(&mut buffer).await {
                    if n == 0 {
                        break;
                    }
                    let mut kept = output.lock().unwrap_or_else(|e| e.into_inner());
                    kept.push_str(&plain(&String::from_utf8_lossy(&buffer[..n])));
                    let over = kept.len().saturating_sub(JOB_BYTES);
                    if over > 0 {
                        let cut = (over..kept.len()).find(|i| kept.is_char_boundary(*i)).unwrap_or(kept.len());
                        kept.drain(..cut);
                    }
                }
            });
        }
        let ended = job.ended.clone();
        tokio::spawn(async move {
            let status = child.wait().await.ok();
            let said = match status.and_then(|s| s.code()) {
                Some(code) => format!("exited with code {code}"),
                None => "ended by a signal".to_string(),
            };
            *ended.lock().unwrap_or_else(|e| e.into_inner()) = Some(said);
        });
        {
            // Ended jobs are kept to be read, as many as command logs are; running ones all are.
            let mut kept = jobs().lock().unwrap_or_else(|e| e.into_inner());
            let done = |job: &Job| job.ended.lock().unwrap_or_else(|e| e.into_inner()).is_some();
            let mut ended_count = kept.iter().filter(|job| done(job)).count();
            kept.retain(|job| {
                let old = ended_count > LOGS && done(job);
                if old {
                    ended_count -= 1;
                }
                !old
            });
            kept.push(job.clone());
        }
        // A moment to see whether it started at all, and what it said first.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let so_far = job.output.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ended = job.ended.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let first = super::clip(&so_far, OUTPUT_HEAD).to_string();
        let body = json!({
            "job": id,
            "log": id,
            "command": job.command,
            "running": ended.is_none(),
            "ended": ended,
            "output_so_far": first,
            "message": format!("Running in the background. Read what it prints with command_output and log \"{id}\"; stop it with stop_job."),
        });
        let shown = format!("{}\n\nIn the background as {id}{}", first.trim_end(), ended.as_ref().map(|e| format!(" · {e}")).unwrap_or_default());
        let mut output = Output::ok(body).shown(shown.trim_start().to_string());
        output.passed = ended.is_none() || ended.as_deref() == Some("exited with code 0");
        output
    }

    /// The process, set up as every command is: in its folder, with no input,
    /// the login shell's PATH, secrets out of its environment, in a group of its own.
    async fn command(&self, workspace: &Workspace) -> tokio::process::Command {
        let path = tokio::task::spawn_blocking(crate::agent::shell_path).await.ok().flatten();
        let mut command = tokio::process::Command::new(&self.program);
        command.args(&self.args).current_dir(&self.folder.path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (name, _) in std::env::vars_os() {
            if secret(&name.to_string_lossy()) {
                command.env_remove(name);
            }
        }
        if let Some(path) = path {
            command.env("PATH", path);
        }
        // Nothing to type into, nothing to page through, nothing to prompt.
        command.env("TERM", "dumb").env("NO_COLOR", "1").env("PAGER", "cat").env("GIT_PAGER", "cat").env("GIT_TERMINAL_PROMPT", "0").env("CI", "1");
        if let Some(thread) = &workspace.thread {
            command.env(crate::agent::THREAD_ENV, thread);
        }
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    /// Watch a command to its end, or its time limit, or until it is stopped.
    async fn watch(self, workspace: &Workspace, cancel: &Cancel, progress: &(dyn Fn(String) + Send + Sync), began: Instant, child: &mut tokio::process::Child) -> Output {
        let group = Group(child.id().map_or(0, |pid| pid as i32));
        let printed: Arc<Mutex<Printed>> = Arc::default();
        // Both streams are read at once, so a program that fills one while
        // nobody reads it never stalls.
        let drain = |stream: Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>| {
            let printed = printed.clone();
            tokio::spawn(async move {
                let Some(mut stream) = stream else { return };
                let mut buffer = vec![0_u8; 16 * 1024];
                while let Ok(n) = stream.read(&mut buffer).await {
                    if n == 0 {
                        break;
                    }
                    printed.lock().unwrap_or_else(|e| e.into_inner()).take(&buffer[..n]);
                }
            })
        };
        let out = drain(child.stdout.take().map(|s| Box::new(s) as _));
        let err = drain(child.stderr.take().map(|s| Box::new(s) as _));

        #[derive(Clone, Copy)]
        enum End {
            Exited,
            Timeout,
            Cancelled,
        }
        let mut exited = None;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut told = 0;
        let limit = tokio::time::sleep(self.limit);
        tokio::pin!(limit);
        let end = loop {
            tokio::select! {
                status = child.wait() => {
                    exited = status.ok();
                    break End::Exited;
                }
                _ = &mut limit => break End::Timeout,
                _ = cancel.cancelled() => break End::Cancelled,
                _ = tick.tick() => {
                    // Shown at a steady pace however fast it prints, and only when there is more.
                    let printed = printed.lock().unwrap_or_else(|e| e.into_inner());
                    if printed.total != told {
                        told = printed.total;
                        progress(printed.latest());
                    }
                }
            }
        };
        let status = match end {
            End::Exited => exited,
            End::Timeout | End::Cancelled => {
                // Asked first, the whole group; then not asked.
                #[cfg(unix)]
                group.signal(libc::SIGTERM);
                #[cfg(not(unix))]
                let _ = child.start_kill();
                if tokio::time::timeout(GRACE, child.wait()).await.is_err() {
                    #[cfg(unix)]
                    group.signal(libc::SIGKILL);
                    let _ = child.start_kill();
                }
                child.wait().await.ok()
            }
        };
        // Whatever it left running goes too: this was one command, not a server.
        drop(group);
        // The streams close when the last process holding them is gone; one
        // that slipped its group isn't waited for.
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            let _ = out.await;
            let _ = err.await;
        })
        .await;
        let elapsed = began.elapsed();
        let printed = printed.lock().unwrap_or_else(|e| e.into_inner());
        let (output, omitted) = printed.bounded();
        let shown = printed.latest();
        let mut body = json!({
            "command": spelled(&self.program, &self.args),
            "cwd": self.folder.shown,
            "duration_ms": elapsed.as_millis() as u64,
            "output": output,
            "truncated": omitted > 0,
        });
        // What was left out can be had: the whole of it is kept for this thread, to page or search.
        if omitted > 0 {
            let cut = printed.total as usize > printed.full.len();
            let id = keep_log(workspace, plain(&String::from_utf8_lossy(&printed.full)), cut);
            body["log"] = json!(id);
            body["log_note"] = json!(format!(
                "The middle of the output was left out here. Read any part of it, or search it, with command_output and log \"{id}\"{}.",
                if cut { " (the first 4 MB of it is kept)" } else { "" }
            ));
        }
        let footer = |what: String| if shown.trim().is_empty() { what } else { format!("{}\n\n{what}", shown.trim_end()) };
        match end {
            End::Timeout => {
                body["message"] = json!(format!("Stopped after the {} s time limit. It did not finish.", self.limit.as_secs()));
                Output::new(Status::Timeout, body, Some(footer(format!("Stopped after {} s: time limit reached.", self.limit.as_secs()))))
            }
            End::Cancelled => {
                body["message"] = json!("Stopped by the user before it finished.");
                Output::new(Status::Cancelled, body, Some(footer("Stopped.".into())))
            }
            End::Exited => {
                let code = status.and_then(|s| s.code());
                body["exit_code"] = json!(code);
                #[cfg(unix)]
                if let Some(signal) = status.and_then(|s| std::os::unix::process::ExitStatusExt::signal(&s)) {
                    body["signal"] = json!(signal);
                }
                let mut output = Output::new(
                    Status::Ok,
                    body,
                    Some(footer(match code {
                        Some(code) => format!("Exit code {code} · {:.1} s", elapsed.as_secs_f64()),
                        None => "Ended by a signal.".into(),
                    })),
                );
                // It ran, which is what the model asked; whether it passed is for the card.
                output.passed = code == Some(0);
                output
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Mode, Prepared, check,
        permission::{Decision, Effect, Rule},
        testing::{self, *},
    };
    use super::*;

    async fn ready(workspace: &Workspace, program: &str, args: &[&str], timeout: Option<u64>) -> Prepared {
        let arguments = json!({"root": null, "cwd": ".", "program": program, "args": args, "timeout_seconds": timeout});
        testing::ready(workspace, Mode::Build, "run_command", arguments).await
    }

    async fn run(workspace: &Workspace, program: &str, args: &[&str]) -> Output {
        ready(workspace, program, args, None).await.run(workspace, &Cancel::default(), &|_| {}).await
    }

    /// What the rules say about running `program` with `args` in `mode`.
    async fn decided(workspace: &Workspace, mode: Mode, program: &str, args: &[&str]) -> Result<(Decision, Checked), Output> {
        let arguments = json!({"root": null, "cwd": ".", "program": program, "args": args, "timeout_seconds": null});
        let checked = check(workspace, mode, "run_command", &arguments.to_string()).await?;
        Ok((checked.decision(), checked))
    }

    #[tokio::test]
    async fn a_command_is_checked_as_what_it_runs() {
        let project = Project::new("run-policy");
        project.write("src/a.rs", "one\n");
        project.write(".env", "TOKEN=abc\n");
        // Ordinary work runs unasked under the defaults.
        let plain = project.workspace();
        for (program, args) in [("cargo", vec!["test"]), ("sh", vec!["-c", "cargo fmt && cargo test 2>&1 | tail -n 5"]), ("git", vec!["commit", "-m", "x"])] {
            let (decision, checked) = decided(&plain, Mode::Build, program, &args).await.unwrap();
            assert_eq!(decision, Decision::Allow, "{program} {args:?}");
            assert!(checked.mutates());
        }
        // A script is checked command by command, not as `sh`.
        let rules = vec![
            Rule::new("shell", "*", Effect::Ask),
            Rule::new("shell", "cargo test *", Effect::Allow),
            Rule::new("shell", "git push *", Effect::Deny),
            Rule::new("edit", "src/*", Effect::Ask),
        ];
        let strict = with_rules(project.workspace(), rules);
        assert_eq!(decided(&strict, Mode::Build, "cargo", &["test", "-p", "core"]).await.unwrap().0, Decision::Allow);
        assert_eq!(decided(&strict, Mode::Build, "sh", &["-c", "cargo test"]).await.unwrap().0, Decision::Allow);
        let (decision, checked) = decided(&strict, Mode::Build, "sh", &["-c", "cargo test && cargo publish --dry-run"]).await.unwrap();
        let Decision::Ask(asking) = decision else { panic!("{decision:?}") };
        assert_eq!(asking.items, [("shell".to_string(), vec!["cargo publish --dry-run".to_string()])], "only what wasn't already allowed is asked about");
        assert_eq!(asking.save, [("shell".to_string(), "cargo test *".to_string()), ("shell".to_string(), "cargo publish *".to_string())]);
        assert_eq!(
            checked.question(&asking),
            "Run `cargo publish --dry-run`? “Allow always” saves shell `cargo test *`, shell `cargo publish *` for this project."
        );
        // A rule that denies reaches inside wrappers, and a program named by its path.
        for (program, args) in [
            ("git", vec!["push", "origin", "main"]),
            ("/usr/bin/git", vec!["push"]),
            ("sh", vec!["-c", "git status && git push"]),
            ("env", vec!["GIT_SSH=x", "git", "push"]),
            ("timeout", vec!["30", "bash", "-lc", "git push --force"]),
        ] {
            let (decision, _) = decided(&strict, Mode::Build, program, &args).await.unwrap();
            assert!(matches!(&decision, Decision::Deny(blocked) if blocked.resource.starts_with("git push")), "{program} {args:?}: {decision:?}");
        }
        // What can't be read can't be shown not to be a push: refused where one is denied. Where none
        // is, it is decided as written, as OpenCode does: under the defaults it runs.
        let (decision, _) = decided(&strict, Mode::Build, "sh", &["-c", "eval \"$CMD\""]).await.unwrap();
        assert!(matches!(&decision, Decision::Deny(blocked) if blocked.rule.is_none() && blocked.text().contains("can't be checked")), "{decision:?}");
        assert_eq!(decided(&plain, Mode::Build, "sh", &["-c", "echo $(date)"]).await.unwrap().0, Decision::Allow);
        let asks = with_rules(project.workspace(), vec![Rule::new("shell", "*", Effect::Ask)]);
        let (decision, checked) = decided(&asks, Mode::Build, "sh", &["-c", "echo $(date)"]).await.unwrap();
        let Decision::Ask(asking) = decision else { panic!("{decision:?}") };
        assert!(asking.save.is_empty() && checked.question(&asking).contains("couldn't check what this runs"), "{}", checked.question(&asking));
        // A change of folder out of the project is `external_directory`, as in OpenCode; allowed by default.
        let (decision, checked) = decided(&plain, Mode::Build, "sh", &["-c", "cd /tmp && ls"]).await.unwrap();
        assert_eq!(decision, Decision::Allow);
        let outside: Vec<_> = checked.requests.iter().filter(|r| r.action == "external_directory").flat_map(|r| r.resources.clone()).collect();
        assert_eq!(outside, [std::fs::canonicalize("/tmp").unwrap().to_string_lossy().into_owned()]);
        let fenced = with_rules(project.workspace(), vec![Rule::new("external_directory", "*", Effect::Ask)]);
        assert!(matches!(decided(&fenced, Mode::Build, "sh", &["-c", "cd /tmp && ls"]).await.unwrap().0, Decision::Ask(_)));
        assert_eq!(decided(&fenced, Mode::Build, "sh", &["-c", "cd src && ls"]).await.unwrap().0, Decision::Allow, "inside the project isn't external");
    }

    #[tokio::test]
    async fn plan_runs_commands_under_the_rules_as_opencodes_plan_does() {
        let project = Project::new("run-plan");
        project.write("a.txt", "one\n");
        let workspace = project.workspace();
        // Plan's own rules are about edits, not the shell: a command runs as the rules say, as in OpenCode.
        for (program, args) in [("ls", vec!["-la"]), ("git", vec!["status", "--short"]), ("touch", vec!["b.txt"]), ("cargo", vec!["build"])] {
            assert_eq!(decided(&workspace, Mode::Plan, program, &args).await.unwrap().0, Decision::Allow, "{program} {args:?}");
        }
        let listed = call(&workspace, Mode::Plan, "run_command", json!({"root": null, "cwd": ".", "program": "cat", "args": ["a.txt"], "timeout_seconds": null})).await;
        assert_eq!(body(&listed)["output"], "one\n");
        // Rules for Plan alone, as OpenCode's `agent.plan.permission`, make it as strict as wanted.
        let store = super::super::permission::Store::memory();
        store.set_mode_rules("plan", vec![Rule::new("shell", "*", Effect::Ask), Rule::new("shell", "git status *", Effect::Allow)]);
        let ruled = Workspace { permissions: Some(store), ..project.workspace() };
        assert!(matches!(decided(&ruled, Mode::Plan, "touch", &["b.txt"]).await.unwrap().0, Decision::Ask(_)));
        assert_eq!(decided(&ruled, Mode::Plan, "git", &["status"]).await.unwrap().0, Decision::Allow);
        assert_eq!(decided(&ruled, Mode::Build, "touch", &["b.txt"]).await.unwrap().0, Decision::Allow, "and Build is untouched by them");
    }

    fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[tokio::test]
    async fn a_command_is_shown_exactly_then_run_where_it_said() {
        let project = Project::new("run");
        project.write("sub/here.txt", "");
        let workspace = Workspace { thread: Some("thread-7".into()), ..project.workspace() };
        let prepared = ready(&workspace, "sh", &["-c", "pwd; echo \"$CHAT_THREAD\"; exit 3"], None).await;
        assert_eq!(prepared.title, "Run sh -c 'pwd; echo \"$CHAT_THREAD\"; exit 3'");
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        let told = body(&done);
        // A failing command is an answer for the model, and a failure to look at.
        assert_eq!((done.status, done.passed, &told["exit_code"], &told["status"]), (Status::Ok, false, &json!(3), &json!("ok")));
        assert_eq!(told["output"], format!("{}\nthread-7\n", project.0.display()));
        assert!(done.shown.unwrap().ends_with("Exit code 3 · 0.0 s"));

        let inside = json!({"root": null, "cwd": "sub", "program": "ls", "args": [], "timeout_seconds": 5});
        let listed = call(&workspace, Mode::Build, "run_command", inside).await;
        assert_eq!((listed.passed, body(&listed)["output"].as_str().unwrap()), (true, "here.txt\n"));
        // A command line as the program is refused, and so is a folder outside.
        for (arguments, expect) in [
            (json!({"root": null, "cwd": ".", "program": "echo hi && rm -rf x", "args": [], "timeout_seconds": null}), "not a command line"),
            (json!({"root": null, "cwd": "..", "program": "ls", "args": [], "timeout_seconds": null}), "outside the project"),
            (json!({"root": null, "cwd": "sub/here.txt", "program": "ls", "args": [], "timeout_seconds": null}), "not a directory"),
            (json!({"root": null, "cwd": ".", "program": "", "args": [], "timeout_seconds": null}), "Give the program"),
        ] {
            let refused = call(&workspace, Mode::Build, "run_command", arguments).await;
            assert!(refused.status == Status::Error && refused.model.contains(expect), "{expect}: {}", refused.model);
        }
        let missing = run(&workspace, "no-such-program-anywhere", &[]).await;
        assert!(missing.status == Status::Error && missing.model.contains("was not found"));
        // Arguments go as they are: nothing expands or splits them.
        let literal = run(&workspace, "echo", &["$HOME", "*", "a b; ls"]).await;
        assert_eq!(body(&literal)["output"], "$HOME * a b; ls\n");
    }

    #[tokio::test]
    async fn secrets_stay_out_of_the_commands_environment() {
        let project = Project::new("env");
        // Safety: test-only; nothing else in this process reads these names.
        unsafe {
            std::env::set_var("CHAT_TEST_PLANTED_API_KEY", "sk-planted");
            std::env::set_var("PLANTED_GITHUB_TOKEN", "ghp-planted");
            std::env::set_var("PLANTED_HARMLESS", "fine");
        }
        let printed = run(&project.workspace(), "env", &[]).await;
        let output = body(&printed)["output"].as_str().unwrap().to_string();
        assert!(!output.contains("planted") || output.contains("PLANTED_HARMLESS=fine"), "{output}");
        assert!(!output.contains("sk-planted") && !output.contains("ghp-planted"), "{output}");
        assert!(output.contains("PLANTED_HARMLESS=fine") && output.contains("TERM=dumb") && output.contains("PATH="));
        assert!(!output.contains("CHAT_THREAD="), "no thread, no tag");
        for name in ["OPENAI_API_KEY", "AWS_SECRET_ACCESS_KEY", "GH_TOKEN", "NPM_AUTH", "DB_PASSWORD", "CHAT_CONFIG_DIR", "SIGNING_KEY"] {
            assert!(secret(name), "{name}");
        }
        for name in ["PATH", "HOME", "CARGO_HOME", "SSH_AUTH_SOCK", "LANG", "KEYBOARD_LAYOUT", "RUSTUP_TOOLCHAIN"] {
            assert!(!secret(name), "{name}");
        }
    }

    #[tokio::test]
    async fn both_streams_are_drained_at_once_and_what_goes_back_is_bounded() {
        let project = Project::new("noisy");
        let workspace = project.workspace();
        // About 4 MB on each stream at the same time: far more than a pipe holds.
        let script = "i=0; while [ $i -lt 40000 ]; do echo \"out $i 0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890\"; echo \"err $i 0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890\" 1>&2; i=$((i+1)); done; echo LAST";
        let shown: Arc<Mutex<Vec<usize>>> = Arc::default();
        let began = Instant::now();
        let seen = shown.clone();
        let done = ready(&workspace, "sh", &["-c", script], Some(60))
            .await
            .run(&workspace, &Cancel::default(), &move |text| seen.lock().unwrap().push(text.len()))
            .await;
        let told = body(&done);
        let output = told["output"].as_str().unwrap();
        assert_eq!((&told["exit_code"], &told["truncated"]), (&json!(0), &json!(true)));
        assert!(output.starts_with("out 0 ") || output.starts_with("err 0 "), "the start is kept");
        // The two streams are two pipes: which one's last lines arrive last isn't for the program to say.
        assert!(output[output.len() - 4096..].contains("LAST") && output.contains("bytes of output omitted"), "and the end");
        assert!(done.model.len() < OUTPUT_HEAD + OUTPUT_TAIL + 2048, "{}", done.model.len());
        // The card was told a bounded amount at a bounded pace, not once per line.
        let shown = shown.lock().unwrap();
        assert!(shown.iter().all(|len| *len <= SHOWN + 8), "{:?}", shown.iter().max());
        assert!(shown.len() as u128 <= began.elapsed().as_millis() / TICK.as_millis() + 2, "{} updates in {:?}", shown.len(), began.elapsed());
    }

    #[tokio::test]
    async fn output_left_out_can_be_paged_and_searched_by_the_thread_that_ran_it() {
        let project = Project::new("logs");
        let workspace = Workspace { thread: Some("thread-1".into()), ..project.workspace() };
        let script = "i=1; while [ $i -le 3000 ]; do echo \"line $i of the build\"; i=$((i+1)); done; echo 'error[E0308]: mismatched types at src/lib.rs:42'";
        let done = run(&workspace, "sh", &["-c", script]).await;
        let told = body(&done);
        assert_eq!(told["truncated"], true);
        let log = told["log"].as_str().expect("a log to page through").to_string();
        assert!(told["log_note"].as_str().unwrap().contains("command_output"));
        assert!(!told["output"].as_str().unwrap().contains("line 1500 of"), "the middle isn't in what was sent");
        // The middle, by range.
        let page = body(&call(&workspace, Mode::Plan, "command_output", json!({"log": log, "start_line": 1500, "line_count": 2, "pattern": null})).await);
        assert_eq!((&page["text"], &page["total_lines"], &page["next_start_line"]), (&json!("1500: line 1500 of the build\n1501: line 1501 of the build"), &json!(3001), &json!(1502)));
        // Or by what it says.
        let found = body(&call(&workspace, Mode::Plan, "command_output", json!({"log": log, "start_line": null, "line_count": null, "pattern": "error\\[E\\d+\\]"})).await);
        assert_eq!((&found["matches"], &found["text"]), (&json!(1), &json!("3001: error[E0308]: mismatched types at src/lib.rs:42")));
        // Another thread, or the same id in another project, finds nothing.
        let other = Workspace { thread: Some("thread-2".into()), ..project.workspace() };
        let refused = call(&other, Mode::Plan, "command_output", json!({"log": log, "start_line": null, "line_count": null, "pattern": null})).await;
        assert!(refused.status == Status::Error && refused.model.contains("no output"), "{}", refused.model);
        // Short output needs no log.
        assert!(body(&run(&workspace, "echo", &["short"]).await).get("log").is_none());
    }

    #[tokio::test]
    async fn output_meant_for_a_terminal_reads_as_text() {
        assert_eq!(plain("\u{1b}[1;32mok\u{1b}[0m 1\r\n\u{1b}]0;title\u{7}progress 1\rprogress 2\r\ndone\u{8}\n"), "ok 1\nprogress 1\nprogress 2\ndone\n");
        let mut printed = Printed::default();
        printed.take(b"all of it");
        assert_eq!((printed.bounded(), printed.latest()), (("all of it".to_string(), 0), "all of it".to_string()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_background_command_keeps_running_is_read_while_it_runs_and_stops_with_what_it_started() {
        let project = Project::new("jobs");
        let workspace = Workspace { thread: Some("thread-jobs".into()), ..project.workspace() };
        // A server of sorts: starts a child, says both pids, then a line every 100ms.
        let script = "sleep 300 & echo \"child $!\"; echo \"shell $$\"; i=0; while true; do i=$((i+1)); echo \"tick $i\"; sleep 0.1; done";
        let arguments = json!({"root": null, "cwd": ".", "program": "sh", "args": ["-c", script], "timeout_seconds": null, "background": true});
        let began = Instant::now();
        let started = call(&workspace, Mode::Build, "run_command", arguments).await;
        assert!(began.elapsed() < Duration::from_secs(10), "it answers without waiting for the command: {:?}", began.elapsed());
        let told = body(&started);
        assert_eq!(told["running"], true, "{told}");
        let job = told["job"].as_str().unwrap().to_string();
        assert!(told["output_so_far"].as_str().unwrap().contains("tick"), "{told}");

        // Its output grows, and command_output reads it, with the job's state.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let read = |workspace: Workspace, job: String| async move {
            body(&call(&workspace, Mode::Plan, "command_output", json!({"log": job, "start_line": null, "line_count": null, "pattern": null})).await)
        };
        let page = read(workspace.clone(), job.clone()).await;
        assert_eq!(page["running"], true, "{page}");
        let text = page["text"].as_str().unwrap().to_string();
        let pid = |name: &str| text.lines().find_map(|l| l.split_once(": ").and_then(|(_, l)| l.strip_prefix(name))).unwrap_or_else(|| panic!("no {name} in {text}")).trim().parse::<i32>().unwrap();
        let (shell, child) = (pid("shell "), pid("child "));
        assert!(alive(shell) && alive(child));

        // Another thread can neither read nor stop it.
        let other = Workspace { thread: Some("thread-other".into()), ..project.workspace() };
        assert_eq!(call(&other, Mode::Build, "stop_job", json!({"job": job})).await.status, Status::Error);

        // Stopping it ends the shell and what it started.
        let stopped = call(&workspace, Mode::Build, "stop_job", json!({"job": job})).await;
        assert_eq!(stopped.status, Status::Ok, "{}", stopped.model);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!alive(shell) && !alive(child), "the shell and its child are gone");
        let after = read(workspace.clone(), job.clone()).await;
        assert_eq!(after["running"], false, "{after}");
        assert!(after["ended"].as_str().unwrap().contains("signal"), "{after}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wait_returns_when_a_background_command_ends_or_when_time_is_up() {
        let project = Project::new("jobs-wait");
        let workspace = Workspace { thread: Some("thread-wait".into()), ..project.workspace() };
        // Nothing running: back at once.
        let idle = body(&call(&workspace, Mode::Build, "wait", json!({})).await);
        assert!(idle["message"].as_str().unwrap().contains("Nothing is running"), "{idle}");

        let start = |script: &str| {
            call(&workspace, Mode::Build, "run_command", json!({"root": null, "cwd": ".", "program": "sh", "args": ["-c", script], "timeout_seconds": null, "background": true}))
        };
        let slow = body(&start("sleep 300").await)["job"].as_str().unwrap().to_string();
        let quick = body(&start("sleep 2; echo built; exit 3").await)["job"].as_str().unwrap().to_string();
        let began = Instant::now();
        let woke = body(&wait(&workspace, &Cancel::default(), Duration::from_secs(30)).await);
        assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
        assert_eq!(woke["finished"][0]["job"], json!(quick), "{woke}");
        assert_eq!((&woke["finished"][0]["ended"], &woke["finished"][0]["output"]), (&json!("exited with code 3"), &json!("built")));
        assert_eq!(woke["running"][0]["job"], json!(slow));

        // Only the slow one left: the limit ends the wait, and Stop does too.
        let timed = body(&wait(&workspace, &Cancel::default(), Duration::from_millis(300)).await);
        assert!(timed["message"].as_str().unwrap().contains("wait again"), "{timed}");
        let cancel = Cancel::default();
        cancel.cancel();
        assert_eq!(wait(&workspace, &cancel, Duration::from_secs(30)).await.status, Status::Cancelled);
        call(&workspace, Mode::Build, "stop_job", json!({"job": slow})).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_thread_runs_only_a_few_background_commands_at_once() {
        let project = Project::new("jobs-limit");
        let workspace = Workspace { thread: Some("thread-limit".into()), ..project.workspace() };
        let start = || call(&workspace, Mode::Build, "run_command", json!({"root": null, "cwd": ".", "program": "sleep", "args": ["300"], "timeout_seconds": null, "background": true}));
        let mut jobs = Vec::new();
        for _ in 0..JOBS_PER_THREAD {
            jobs.push(body(&start().await)["job"].as_str().unwrap().to_string());
        }
        let refused = start().await;
        assert!(refused.status == Status::Error && refused.model.contains("stop_job"), "{}", refused.model);
        for job in jobs {
            call(&workspace, Mode::Build, "stop_job", json!({"job": job})).await;
        }
        let last = body(&start().await);
        assert_eq!(last["running"], true);
        call(&workspace, Mode::Build, "stop_job", json!({"job": last["job"]})).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_and_timing_out_end_everything_the_command_started() {
        let project = Project::new("tree");
        let workspace = project.workspace();
        // A shell that starts a child of its own, says both pids, and waits.
        let script = "sleep 300 & echo \"child $!\"; echo \"shell $$\"; wait";
        let pids = |output: &Output| {
            let told = body(output);
            let text = told["output"].as_str().unwrap().to_string();
            let pid =
                |name: &str| text.lines().find_map(|l| l.strip_prefix(name)).unwrap_or_else(|| panic!("no {name} in {told}")).trim().parse::<i32>().unwrap();
            (pid("shell"), pid("child"))
        };

        // The first run asks the login shell for its PATH, which takes a moment: not part of what's timed here.
        assert!(run(&workspace, "true", &[]).await.passed);

        // Stopped by the person.
        let cancel = Cancel::default();
        let prepared = ready(&workspace, "sh", &["-c", script], None).await;
        let stopper = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            stopper.cancel();
        });
        let began = Instant::now();
        let stopped = prepared.run(&workspace, &cancel, &|_| {}).await;
        assert_eq!(stopped.status, Status::Cancelled);
        assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
        let (shell, child) = pids(&stopped);
        assert!(!alive(shell) && !alive(child), "the shell and what it started are gone, and reaped");

        // Out of time.
        let timed = ready(&workspace, "sh", &["-c", script], Some(1)).await.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!(timed.status, Status::Timeout);
        assert!(timed.model.contains("1 s time limit"));
        let (shell, child) = pids(&timed);
        assert!(!alive(shell) && !alive(child));

        // A program that won't stop when asked is killed.
        let stubborn = ready(&workspace, "sh", &["-c", "trap '' TERM; echo \"shell $$\"; echo \"child $$\"; while :; do sleep 1; done"], Some(1)).await;
        let killed = stubborn.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!(killed.status, Status::Timeout);
        assert!(!alive(pids(&killed).0));

        // A command that finishes but leaves something running doesn't leave it for long.
        let left = run(&workspace, "sh", &["-c", "sleep 300 & echo \"child $!\"; echo \"shell $$\""]).await;
        assert_eq!(body(&left)["exit_code"], 0);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!alive(pids(&left).1), "what it left behind is stopped");

        // The run itself dropped, as when the thread closes: nothing survives it.
        let prepared = ready(&workspace, "sh", &["-c", "echo $$ > pid; sleep 300"], None).await;
        let (workspace2, cancel) = (workspace.clone(), Cancel::default());
        let running = tokio::spawn(async move { prepared.run(&workspace2, &cancel, &|_| {}).await });
        let mut pid = None;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            pid = std::fs::read_to_string(project.0.join("pid")).ok().and_then(|p| p.trim().parse::<i32>().ok());
            if pid.is_some() {
                break;
            }
        }
        let pid = pid.expect("the command started");
        running.abort();
        let _ = running.await;
        for _ in 0..100 {
            if !alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive(pid), "dropped, and gone");
    }
}
