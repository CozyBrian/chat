//! Looking at the project without changing it: reading files, listing and
//! finding them, searching their text, and asking Git what has changed.
use super::{
    Access, Action, Cancel, Checked, FILE_BYTES, GIT_BYTES, LINE_CHARS, MATCHES, Output, PAGE, READ_BYTES, READ_LINES, Stage, WALK, Workspace, clip,
    paths::Target,
    permission::{Policy, Request},
    revision, sensitive,
};
use crate::agent::Kind;
use serde::Deserialize;
use serde_json::json;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// A read that has been checked: what to look at, and how.
pub(super) enum Read {
    File { target: Target, start: u64, count: u64 },
    List { target: Target, from: usize },
    Glob { target: Target, pattern: String, from: usize },
    Grep { target: Target, pattern: String, glob: Option<String>, literal: bool },
    GitStatus { target: Target },
    GitDiff { target: Target, path: Option<String>, staged: bool },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileArgs {
    root: Option<String>,
    path: String,
    start_line: Option<u64>,
    line_count: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListArgs {
    root: Option<String>,
    path: String,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GlobArgs {
    root: Option<String>,
    pattern: String,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GrepArgs {
    root: Option<String>,
    path: String,
    pattern: String,
    glob: Option<String>,
    #[serde(default)]
    literal: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StatusArgs {
    root: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DiffArgs {
    root: Option<String>,
    path: Option<String>,
    #[serde(default)]
    staged: bool,
}

fn ready(title: String, kind: Kind, target: &Target, requests: Vec<Request>, read: Read) -> Result<Checked, Output> {
    Ok(Checked::new(title, kind, Access::Read, vec![target.path.clone()], requests, Stage::Ready { diffs: Vec::new(), action: Action::Read(read) }))
}

/// Reading what is at `target`: allowed again, once approved, for that path alone.
fn reading(workspace: &Workspace, target: &Target) -> Request {
    Request::new("read", workspace.resources(target))
}

fn cursor(cursor: Option<String>) -> Result<usize, Output> {
    match cursor.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        None => Ok(0),
        Some(at) => at.parse().map_err(|_| Output::error("The cursor isn't one a previous call returned.")),
    }
}

pub(super) fn file(workspace: &Workspace, args: FileArgs) -> Result<Checked, Output> {
    let target = workspace.existing(args.root.as_deref(), &args.path).map_err(Output::error)?;
    if target.path.is_dir() {
        return Err(Output::error(format!("`{}` is a directory. Use list_directory.", target.shown)));
    }
    let start = args.start_line.unwrap_or(1).max(1);
    let count = args.line_count.unwrap_or(READ_LINES).clamp(1, 2000);
    let title = match (start, args.line_count) {
        (1, None) => format!("Read {}", target.shown),
        _ => format!("Read {} · lines {start}–{}", target.shown, start + count - 1),
    };
    ready(title, Kind::Read, &target.clone(), vec![reading(workspace, &target)], Read::File { target, start, count })
}

pub(super) fn list(workspace: &Workspace, args: ListArgs) -> Result<Checked, Output> {
    let target = workspace.existing(args.root.as_deref(), &args.path).map_err(Output::error)?;
    if !target.path.is_dir() {
        return Err(Output::error(format!("`{}` is a file. Use read_file.", target.shown)));
    }
    let from = cursor(args.cursor)?;
    ready(format!("List {}", target.shown), Kind::Search, &target.clone(), vec![reading(workspace, &target)], Read::List { target, from })
}

pub(super) fn glob(workspace: &Workspace, args: GlobArgs) -> Result<Checked, Output> {
    let target = workspace.existing(args.root.as_deref(), ".").map_err(Output::error)?;
    let pattern = args.pattern.trim().to_string();
    if pattern.is_empty() || pattern.starts_with('/') || pattern.starts_with('!') || pattern.split('/').any(|part| part == "..") {
        return Err(Output::error("The pattern must be a glob relative to the project root, such as `src/**/*.rs`."));
    }
    let from = cursor(args.cursor)?;
    let requests = vec![Request::new("glob", vec![pattern.clone()])];
    ready(format!("Find {pattern}"), Kind::Search, &target.clone(), requests, Read::Glob { target, pattern, from })
}

pub(super) fn grep(workspace: &Workspace, args: GrepArgs) -> Result<Checked, Output> {
    let target = workspace.existing(args.root.as_deref(), &args.path).map_err(Output::error)?;
    if args.pattern.is_empty() {
        return Err(Output::error("The pattern is empty."));
    }
    let query = query(&args.pattern, args.glob.as_deref(), args.literal);
    query
        .matcher()
        .map_err(|e| Output::error(format!("The pattern isn't a valid regular expression: {e}. Pass literal: true to search for it as plain text.")))?;
    let glob = args.glob.map(|g| g.trim().to_string()).filter(|g| !g.is_empty());
    if glob.as_deref().is_some_and(|g| g.starts_with('!') || g.split('/').any(|part| part == "..")) {
        return Err(Output::error("The glob must name files to include, relative to the search path."));
    }
    let title = match target.shown.as_str() {
        "." => format!("Search for {}", clip(&args.pattern, 80)),
        within => format!("Search {within} for {}", clip(&args.pattern, 80)),
    };
    let requests = vec![Request::new("grep", vec![args.pattern.clone()]), reading(workspace, &target)];
    ready(title, Kind::Search, &target.clone(), requests, Read::Grep { target, pattern: args.pattern, glob, literal: args.literal })
}

pub(super) fn git_status(workspace: &Workspace, args: StatusArgs) -> Result<Checked, Output> {
    let target = workspace.existing(args.root.as_deref(), ".").map_err(Output::error)?;
    ready("Git status".into(), Kind::Read, &target.clone(), vec![Request::new("git", vec!["status".into()])], Read::GitStatus { target })
}

pub(super) fn git_diff(workspace: &Workspace, args: DiffArgs) -> Result<Checked, Output> {
    let target = workspace.existing(args.root.as_deref(), ".").map_err(Output::error)?;
    let mut requests = vec![Request::new("git", vec!["diff".into()])];
    let path = match args.path.as_deref().map(str::trim).filter(|p| !p.is_empty() && *p != ".") {
        // Checked as any path is; one that was deleted is still worth a diff, so it needn't exist.
        Some(path) => Some(
            workspace
                .existing(args.root.as_deref(), path)
                .map(|named| {
                    // A diff of one file quotes it: that is a read of it.
                    requests.push(reading(workspace, &named));
                    named.shown
                })
                .or_else(|why| if why.contains("doesn't exist") { Ok(path.to_string()) } else { Err(Output::error(why)) })?,
        ),
        None => None,
    };
    let title = match (&path, args.staged) {
        (Some(path), true) => format!("Git diff · staged · {path}"),
        (Some(path), false) => format!("Git diff · {path}"),
        (None, true) => "Git diff · staged".into(),
        (None, false) => "Git diff".into(),
    };
    ready(title, Kind::Read, &target.clone(), requests, Read::GitDiff { target, path, staged: args.staged })
}

fn query(pattern: &str, glob: Option<&str>, literal: bool) -> crate::project_search::Query {
    crate::project_search::Query {
        text: pattern.to_string(),
        case_sensitive: true,
        whole_word: false,
        regex: !literal,
        include: glob.unwrap_or_default().to_string(),
        exclude: String::new(),
    }
}

impl Read {
    pub(super) async fn run(self, workspace: &Workspace, policy: Arc<Policy>, cancel: &Cancel) -> Output {
        // A walk can be long: it is told to stop the moment the run is.
        let stop = Arc::new(AtomicBool::new(false));
        let work = tokio::task::spawn_blocking({
            let (workspace, stop) = (workspace.clone(), stop.clone());
            move || match self {
                Read::File { target, start, count } => read_file(&workspace, &target, start, count),
                Read::List { target, from } => list_directory(&target, from),
                Read::Glob { target, pattern, from } => find(&workspace, &target, &pattern, from, &stop),
                Read::Grep { target, pattern, glob, literal } => search(&workspace, &policy, &target, &pattern, glob.as_deref(), literal, &stop),
                Read::GitStatus { target } => git(&target, &["status", "--porcelain=v1", "--branch", "--untracked-files=normal"], None, &stop),
                Read::GitDiff { target, path, staged } => git_diff_of(&workspace, &policy, &target, path.as_deref(), staged, &stop),
            }
        });
        tokio::select! {
            output = work => output.unwrap_or_else(|_| Output::error("The tool stopped unexpectedly.")),
            _ = cancel.cancelled() => {
                stop.store(true, Ordering::SeqCst);
                Output::failed(super::Status::Cancelled, "Stopped by the user before it finished.")
            }
        }
    }
}

/// Whether the first stretch of a file says it isn't text.
fn binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(8192)].contains(&0)
}

fn read_file(workspace: &Workspace, target: &Target, start: u64, count: u64) -> Output {
    let size = std::fs::metadata(&target.path).map(|m| m.len()).unwrap_or(0);
    if size > FILE_BYTES {
        return Output::error(format!("`{}` is {size} bytes, too large to read. Search it with grep instead.", target.shown));
    }
    let bytes = match std::fs::read(&target.path) {
        Ok(bytes) => bytes,
        Err(e) => return Output::error(format!("`{}` couldn't be read: {}.", target.shown, e.kind())),
    };
    if binary(&bytes) {
        return Output::error(format!("`{}` is a binary file, not text.", target.shown));
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Output::error(format!("`{}` is not valid UTF-8 text.", target.shown));
    };
    let total = text.lines().count() as u64;
    let (mut out, mut last, mut cut) = (String::new(), start - 1, false);
    for (number, line) in text.lines().enumerate().map(|(i, line)| (i as u64 + 1, line)).skip(start as usize - 1).take(count as usize) {
        let shown: String = line.chars().take(LINE_CHARS).collect();
        let long = shown.len() < line.len();
        let row = if long { format!("{number}: {shown}… [line cut: {} characters]\n", line.chars().count()) } else { format!("{number}: {shown}\n") };
        // Whole lines only, so what is returned can be quoted back exactly.
        if out.len() + row.len() > READ_BYTES && !out.is_empty() {
            cut = true;
            break;
        }
        out.push_str(&row);
        last = number;
    }
    let more = last < total && (cut || last + 1 >= start);
    let mut body = json!({
        "path": target.shown,
        "revision": revision(&bytes),
        // What is on disk. An editor's unsaved changes are not in it.
        "source": "disk",
        "start_line": start,
        "end_line": last,
        "total_lines": total,
        "text": out.trim_end_matches('\n'),
        "truncated": more,
        "next_start_line": if more { json!(last + 1) } else { json!(null) },
    });
    if start > total && total > 0 {
        body["message"] = json!(format!("The file has {total} lines."));
    }
    if workspace.unsaved(&target.path) {
        body["unsaved_editor_changes"] = json!(true);
        body["message"] = json!("The user has unsaved changes to this file in an editor. This is the saved copy on disk.");
    }
    Output::ok(body).shown(out)
}

fn list_directory(target: &Target, from: usize) -> Output {
    let entries = match std::fs::read_dir(&target.path) {
        Ok(entries) => entries,
        Err(e) => return Output::error(format!("`{}` couldn't be listed: {}.", target.shown, e.kind())),
    };
    let mut all: Vec<(String, &'static str)> = entries
        .flatten()
        .filter(|entry| entry.file_name() != ".git")
        .map(|entry| {
            let kind = match entry.file_type() {
                Ok(kind) if kind.is_dir() => "directory",
                Ok(kind) if kind.is_symlink() => "link",
                Ok(kind) if kind.is_file() => "file",
                _ => "other",
            };
            (entry.file_name().to_string_lossy().into_owned(), kind)
        })
        .collect();
    all.sort();
    let total = all.len();
    let page: Vec<_> = all.into_iter().skip(from).take(PAGE).collect();
    let next = (from + page.len() < total).then(|| (from + page.len()).to_string());
    let shown = page.iter().map(|(name, kind)| if *kind == "directory" { format!("{name}/") } else { name.clone() }).collect::<Vec<_>>().join("\n");
    let entries: Vec<_> = page.into_iter().map(|(name, kind)| json!({ "name": name, "type": kind })).collect();
    Output::ok(json!({ "path": target.shown, "entries": entries, "total": total, "next_cursor": next })).shown(shown)
}

/// Walk `under` the way the project's own search does: ignore files count,
/// Git's folder is never entered, and secrets are passed over.
fn walker(under: &Path) -> ignore::WalkBuilder {
    let mut walk = ignore::WalkBuilder::new(under);
    walk.hidden(false).parents(true).git_ignore(true).git_global(true).git_exclude(true).require_git(false).max_depth(Some(32)).follow_links(false);
    walk.filter_entry(|entry| entry.file_name() != ".git");
    walk
}

fn find(workspace: &Workspace, target: &Target, pattern: &str, from: usize, stop: &AtomicBool) -> Output {
    let mut globs = ignore::overrides::OverrideBuilder::new(&target.path);
    if let Err(e) = globs.add(pattern) {
        return Output::error(format!("The pattern isn't a valid glob: {e}."));
    }
    let Ok(globs) = globs.build() else { return Output::error("The pattern isn't a valid glob.") };
    let began = Instant::now();
    let (mut found, mut partial) = (Vec::new(), false);
    // The pattern picks among the files the walk reaches; it doesn't bring
    // back what the project's ignore files leave out.
    for entry in walker(&target.path).build().flatten() {
        if stop.load(Ordering::Relaxed) || began.elapsed() > WALK || found.len() >= 20_000 {
            partial = true;
            break;
        }
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(&target.path) else { continue };
        if globs.matched(relative, false).is_whitelist() && !sensitive(relative) {
            found.push(workspace.name(&target.root, entry.path()));
        }
    }
    found.sort();
    let total = found.len();
    let page: Vec<String> = found.into_iter().skip(from).take(PAGE).collect();
    let next = (from + page.len() < total).then(|| (from + page.len()).to_string());
    let shown = page.join("\n");
    let mut body = json!({ "pattern": pattern, "paths": page, "total": total, "next_cursor": next });
    if partial {
        body["message"] = json!("The walk was cut short, so there may be more. Use a narrower pattern.");
    }
    Output::ok(body).shown(shown)
}

fn search(workspace: &Workspace, policy: &Policy, target: &Target, pattern: &str, glob: Option<&str>, literal: bool, stop: &Arc<AtomicBool>) -> Output {
    let query = query(pattern, glob, literal);
    let began = Instant::now();
    let found: Mutex<Vec<crate::project_search::FileMatches>> = Mutex::default();
    let (seen, limited) = (std::sync::atomic::AtomicUsize::new(0), AtomicBool::new(false));
    // Files with a match that the rules don't simply allow reading: named, never quoted.
    let guarded: Mutex<Vec<String>> = Mutex::default();
    let summary = crate::project_search::search(std::slice::from_ref(&target.path), &query, stop, |file| {
        if file.path.strip_prefix(&target.root.path).is_ok_and(sensitive) {
            return;
        }
        // A search is a read of every file it quotes: one the rules would
        // ask about or refuse gives up none of its lines this way.
        // The file the search was pointed at is the one the call itself answered for.
        if file.path != target.path && !policy.allows("read", &workspace.resource(&target.root, &file.path)) {
            guarded.lock().unwrap_or_else(|e| e.into_inner()).push(workspace.name(&target.root, &file.path));
            return;
        }
        // Far more than is returned is never gathered: the walk is told to stop.
        let lines = file.lines.iter().filter(|line| !line.matches.is_empty()).count();
        if seen.fetch_add(lines, Ordering::Relaxed) + lines >= MATCHES * 4 || began.elapsed() > WALK {
            limited.store(true, Ordering::Relaxed);
            stop.store(true, Ordering::Relaxed);
        }
        found.lock().unwrap_or_else(|e| e.into_inner()).push(file);
    });
    if let Err(why) = summary {
        return Output::error(format!("The search couldn't run: {why}."));
    }
    let mut files = found.into_inner().unwrap_or_else(|e| e.into_inner());
    // Walked by several threads at once; said in one order every time.
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let (mut matches, mut shown, mut total) = (Vec::new(), String::new(), 0);
    for file in &files {
        let path = workspace.name(&target.root, &file.path);
        for line in file.lines.iter().filter(|line| !line.matches.is_empty()) {
            total += 1;
            if matches.len() < MATCHES {
                shown.push_str(&format!("{path}:{}: {}\n", line.number + 1, line.text));
                matches.push(json!({ "path": path, "line": line.number + 1, "text": line.text }));
            }
        }
    }
    let truncated = total > matches.len() || limited.load(Ordering::Relaxed);
    let mut body = json!({ "pattern": pattern, "matches": matches, "truncated": truncated });
    if truncated {
        body["message"] = json!(format!("Showing the first {} matching lines; there are more. Narrow the path, the glob or the pattern.", matches.len()));
    }
    let mut guarded = guarded.into_inner().unwrap_or_else(|e| e.into_inner());
    guarded.sort();
    if !guarded.is_empty() {
        guarded.truncate(20);
        body["not_searched"] = json!(guarded);
        body["note"] = json!("The files in not_searched matched but need permission to read, so their lines are left out. Read one with read_file if you need it.");
    }
    if matches.is_empty() {
        shown = "No matches.".into();
    }
    Output::ok(body).shown(shown)
}

/// A diff of the root, leaving out every changed file the rules don't
/// simply allow reading: a diff quotes what it compares.
fn git_diff_of(workspace: &Workspace, policy: &Policy, target: &Target, path: Option<&str>, staged: bool, stop: &AtomicBool) -> Output {
    let cached: &[&str] = if staged { &["--cached"] } else { &[] };
    let names = [&["diff", "--no-ext-diff", "--no-textconv", "--name-only", "-z"], cached].concat();
    let listed = match git_raw(target, &names, &path.into_iter().map(str::to_string).collect::<Vec<_>>(), stop) {
        Ok(listed) => listed,
        Err(output) => return output,
    };
    let guarded: Vec<String> = listed
        .split('\0')
        .filter(|name| !name.is_empty() && Some(*name) != path)
        .filter(|name| sensitive(Path::new(name)) || !policy.allows("read", &workspace.resource(&target.root, &target.root.path.join(name))))
        .map(str::to_string)
        .collect();
    let args = [&["diff", "--no-ext-diff", "--no-textconv", "--no-color", "--stat", "--patch"], cached].concat();
    let mut paths: Vec<String> = path.into_iter().map(str::to_string).collect();
    if !guarded.is_empty() && paths.is_empty() {
        paths.push(".".into());
    }
    paths.extend(guarded.iter().map(|name| format!(":(exclude,top,literal){name}")));
    let mut output = match git_raw(target, &args, &paths, stop) {
        Ok(text) => git_output(&text),
        Err(output) => return output,
    };
    if !guarded.is_empty()
        && let Ok(mut body) = serde_json::from_str::<serde_json::Value>(&output.model)
    {
        body["not_shown"] = json!(guarded);
        body["note"] = json!("The files in not_shown changed too, but need permission to read, so their changes are left out.");
        output.model = body.to_string();
    }
    output
}

fn git(target: &Target, args: &[&str], path: Option<&str>, stop: &AtomicBool) -> Output {
    match git_raw(target, args, &path.into_iter().map(str::to_string).collect::<Vec<_>>(), stop) {
        Ok(text) => git_output(&text),
        Err(output) => output,
    }
}

/// What Git printed, bounded, as a result.
fn git_output(text: &str) -> Output {
    let cut = clip(text, GIT_BYTES);
    let truncated = cut.len() < text.len();
    let mut body = json!({ "output": cut, "truncated": truncated });
    if truncated {
        body["message"] = json!("The output was cut short. Ask for one path at a time.");
    } else if cut.trim().is_empty() {
        body["message"] = json!("Nothing to show: no changes.");
    }
    Output::ok(body).shown(cut.to_string())
}

/// Ask Git about the root, changing nothing: no locks taken, no pager, no
/// helper programs a repository's settings could name.
fn git_raw(target: &Target, args: &[&str], paths: &[String], stop: &AtomicBool) -> Result<String, Output> {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(&target.path)
        .args(["--no-pager", "--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.quotepath=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if !paths.is_empty() {
        command.arg("--").args(paths);
    }
    if let Some(path) = crate::agent::shell_path() {
        command.env("PATH", path);
    }
    if stop.load(Ordering::Relaxed) {
        return Err(Output::failed(super::Status::Cancelled, "Stopped by the user before it ran."));
    }
    let output = match command.output() {
        Ok(output) => output,
        Err(e) => return Err(Output::error(format!("Git couldn't be run: {}.", e.kind()))),
    };
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        let why = why.lines().next().unwrap_or("git failed").trim_start_matches("fatal: ").to_string();
        return Err(Output::error(if why.contains("not a git repository") {
            "This project root is not a Git repository.".to_string()
        } else {
            format!("Git said: {}.", clip(&why, 300))
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::super::{Mode, Status, Unsaved, testing::*};
    use super::*;

    fn fixture(name: &str) -> Project {
        let project = Project::new(name);
        project.write(".gitignore", "target/\n*.log\n");
        project.write("src/lib.rs", "pub mod parser;\n\npub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n");
        project.write("src/parser.rs", "/// Reads a number.\npub fn parse_number(text: &str) -> Option<i64> {\n    text.trim().parse().ok()\n}\n");
        project.write("tests/parser.rs", "use fixture::parser::parse_number;\n\n#[test]\nfn reads() {\n    assert_eq!(parse_number(\" 7 \"), Some(7));\n}\n");
        project.write("target/debug/out.rs", "pub fn parse_number() {}\n");
        project.write("build.log", "parse_number failed\n");
        project.write(".env", "API_TOKEN=parse_number\n");
        project.write(".git/HEAD", "parse_number\n");
        project.write("image.bin", [0_u8, 159, 146, 150, 0, 1]);
        project
    }

    #[tokio::test]
    async fn a_file_is_read_in_numbered_bounded_slices() {
        let project = fixture("read");
        let workspace = project.workspace();
        let read = |path: &str, start: Option<u64>, count: Option<u64>| {
            let (workspace, path) = (workspace.clone(), path.to_string());
            async move { call(&workspace, Mode::Plan, "read_file", json!({"root": null, "path": path, "start_line": start, "line_count": count})).await }
        };
        let whole = body(&read("src/lib.rs", None, None).await);
        assert_eq!(whole["text"], "1: pub mod parser;\n2: \n3: pub fn add(a: i32, b: i32) -> i32 {\n4:     a + b\n5: }");
        assert_eq!(
            (&whole["status"], &whole["total_lines"], &whole["truncated"], &whole["next_start_line"]),
            (&json!("ok"), &json!(5), &json!(false), &json!(null))
        );
        assert_eq!(whole["revision"], revision(project.read("src/lib.rs").as_bytes()));
        assert_eq!(whole["source"], "disk");
        let slice = body(&read("src/lib.rs", Some(3), Some(2)).await);
        assert_eq!(
            (slice["text"].as_str().unwrap(), &slice["end_line"], &slice["truncated"], &slice["next_start_line"]),
            ("3: pub fn add(a: i32, b: i32) -> i32 {\n4:     a + b", &json!(4), &json!(true), &json!(5))
        );
        assert!(body(&read("src/lib.rs", Some(40), None).await)["message"].as_str().unwrap().contains("5 lines"));

        // Not text, not there, not allowed: each says which, and none says where the project is.
        for (path, expect) in
            [("image.bin", "binary file"), ("src", "is a directory"), ("nope.rs", "doesn't exist"), ("keys/id_rsa", "credentials"), ("../x", "outside the project")]
        {
            let refused = read(path, None, None).await;
            assert!(refused.status == Status::Error && refused.model.contains(expect), "{path}: {}", refused.model);
            assert!(!refused.model.contains(&*project.0.to_string_lossy()), "{}", refused.model);
        }
        project.write("latin.txt", [b'c', b'a', b'f', 0xe9, b'\n']);
        assert!(read("latin.txt", None, None).await.model.contains("not valid UTF-8"));

        // A huge line is cut, and a huge file comes a page at a time, in whole lines.
        project.write("wide.txt", format!("{}\nshort\n", "x".repeat(50_000)));
        let wide = body(&read("wide.txt", None, None).await);
        let text = wide["text"].as_str().unwrap();
        assert!(text.len() < 3000 && text.contains("[line cut: 50000 characters]") && text.ends_with("2: short"), "{}", text.len());
        project.write("long.txt", (1..=5000).map(|n| format!("line {n} {}\n", "y".repeat(60))).collect::<String>());
        let first = body(&read("long.txt", None, Some(2000)).await);
        let returned = first["text"].as_str().unwrap();
        assert!(returned.len() <= READ_BYTES && first["truncated"] == true);
        let next = first["next_start_line"].as_u64().unwrap();
        assert!(returned.ends_with(&format!("{}: line {} {}", next - 1, next - 1, "y".repeat(60))), "a page ends on a whole line");
        let second = body(&read("long.txt", Some(next), Some(1)).await);
        assert!(second["text"].as_str().unwrap().starts_with(&format!("{next}: line {next} ")));

        // A file with unsaved edits in an editor is read from disk, and says so.
        let unsaved = Unsaved::default();
        unsaved.set(1, [project.0.join("src/lib.rs")]);
        let watched = Workspace { buffers: Some(Arc::new(unsaved)), ..project.workspace() };
        let dirty =
            body(&call(&watched, Mode::Plan, "read_file", json!({"root": null, "path": "src/lib.rs", "start_line": null, "line_count": null})).await);
        assert_eq!((&dirty["unsaved_editor_changes"], &dirty["source"]), (&json!(true), &json!("disk")));
    }

    #[tokio::test]
    async fn listing_and_finding_skip_what_the_project_ignores() {
        let project = fixture("find");
        let workspace = project.workspace();
        let listed = body(&call(&workspace, Mode::Plan, "list_directory", json!({"root": null, "path": ".", "cursor": null})).await);
        let names: Vec<&str> = listed["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(names, [".env", ".gitignore", "build.log", "image.bin", "src", "target", "tests"], "sorted, without Git's folder");
        assert_eq!(listed["entries"][4], json!({"name": "src", "type": "directory"}));

        let found = body(&call(&workspace, Mode::Plan, "glob", json!({"root": null, "pattern": "**/*.rs", "cursor": null})).await);
        assert_eq!(found["paths"], json!(["src/lib.rs", "src/parser.rs", "tests/parser.rs"]), "nothing from target/");
        let all = body(&call(&workspace, Mode::Plan, "glob", json!({"root": null, "pattern": "**/*", "cursor": null})).await);
        let all: Vec<&str> = all["paths"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
        // An environment file's name is no secret; what is in it is asked about when it is read.
        assert!(!all.iter().any(|p| p.starts_with(".git/") || p.ends_with(".log")) && all.contains(&".env"), "{all:?}");
        for bad in ["../**", "/etc/*", "!src"] {
            assert_eq!(call(&workspace, Mode::Plan, "glob", json!({"root": null, "pattern": bad, "cursor": null})).await.status, Status::Error, "{bad}");
        }

        // Pages: 450 files come 200 at a time, each once, in order.
        for n in 0..450 {
            project.write(&format!("many/f{n:03}.txt"), "");
        }
        let (mut cursor, mut seen) = (json!(null), Vec::new());
        loop {
            let page = body(&call(&workspace, Mode::Plan, "list_directory", json!({"root": null, "path": "many", "cursor": cursor})).await);
            seen.extend(page["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()));
            cursor = page["next_cursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        assert_eq!((seen.len(), seen.first().unwrap().as_str(), seen.last().unwrap().as_str()), (450, "f000.txt", "f449.txt"));
        let page = body(&call(&workspace, Mode::Plan, "glob", json!({"root": null, "pattern": "many/*.txt", "cursor": "400"})).await);
        assert_eq!((page["paths"].as_array().unwrap().len(), &page["total"], &page["next_cursor"]), (50, &json!(450), &json!(null)));
    }

    #[tokio::test]
    async fn a_search_finds_a_symbol_with_its_file_and_line_and_stays_bounded() {
        let project = fixture("grep");
        let workspace = project.workspace();
        let grep = |path: &str, pattern: &str, glob: Option<&str>, literal: bool| {
            let (workspace, arguments) = (workspace.clone(), json!({"root": null, "path": path, "pattern": pattern, "glob": glob, "literal": literal}));
            async move { call(&workspace, Mode::Plan, "grep", arguments).await }
        };
        let found = body(&grep(".", "parse_number", None, true).await);
        let at: Vec<(String, u64)> =
            found["matches"].as_array().unwrap().iter().map(|m| (m["path"].as_str().unwrap().to_string(), m["line"].as_u64().unwrap())).collect();
        // The definition and its uses; not the ignored build output, the log, the secrets or Git's folder.
        assert_eq!(at, [("src/parser.rs".into(), 2), ("tests/parser.rs".into(), 1), ("tests/parser.rs".into(), 5)]);
        assert_eq!(found["matches"][0]["text"], "pub fn parse_number(text: &str) -> Option<i64> {");
        assert_eq!(found["truncated"], false);
        let narrowed = body(&grep("src", r"fn \w+\(", Some("*.rs"), false).await);
        assert_eq!(narrowed["matches"].as_array().unwrap().len(), 2);
        assert_eq!(body(&grep(".", "fn add(", None, true).await)["matches"][0]["line"], 3, "plain text, parenthesis and all");
        assert!(grep(".", "fn add(", None, false).await.model.contains("isn't a valid regular expression"));
        assert_eq!(body(&grep(".", "no such thing anywhere", None, true).await)["matches"], json!([]));

        // A project full of matches returns a bounded number of bounded lines, and says there are more.
        for n in 0..300 {
            project.write(&format!("gen/m{n:03}.txt"), format!("needle {}\n", "z".repeat(5000)));
        }
        let many = grep(".", "needle", None, true).await;
        let found = body(&many);
        assert_eq!((found["matches"].as_array().unwrap().len(), &found["truncated"]), (MATCHES, &json!(true)));
        assert!(many.model.len() < 64 * 1024, "{}", many.model.len());
    }

    #[tokio::test]
    async fn two_projects_are_searched_apart() {
        let (one, two) = (fixture("first"), Project::new("second"));
        two.write("notes.txt", "only in the second\n");
        let both = Workspace::open(&one.0, &[two.0.clone()]).unwrap();
        let second = both.roots[1].id.clone();
        let search = |workspace: Workspace, root: serde_json::Value| async move {
            body(
                &call(&workspace, Mode::Plan, "grep", json!({"root": root, "path": ".", "pattern": "only in the second", "glob": null, "literal": true}))
                    .await,
            )
        };
        // Searched at the same moment, each in its own root: neither sees the other's files.
        let (main, other, alone) = tokio::join!(search(both.clone(), json!(null)), search(both.clone(), json!(second)), search(one.workspace(), json!(null)));
        assert_eq!((main["matches"].as_array().unwrap().len(), alone["matches"].as_array().unwrap().len()), (0, 0));
        assert_eq!(other["matches"][0]["path"], "notes.txt");
        // A session opened on the first project alone has no way to name the second.
        let reach =
            call(&one.workspace(), Mode::Plan, "read_file", json!({"root": second, "path": "notes.txt", "start_line": null, "line_count": null})).await;
        assert!(reach.model.contains("no project root"), "{}", reach.model);
    }

    #[tokio::test]
    async fn git_is_asked_without_being_changed() {
        let project = Project::new("git");
        let workspace = project.workspace();
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git").arg("-C").arg(&project.0).args(args).output().unwrap();
            assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        };
        let status = call(&workspace, Mode::Plan, "git_status", json!({"root": null})).await;
        assert!(status.model.contains("not a Git repository"), "{}", status.model);
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        project.write("a.txt", "one\n");
        project.write("b.txt", "bee\n");
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "first"]);
        project.write("a.txt", "two\n");
        project.write("c.txt", "new\n");
        let status = body(&call(&workspace, Mode::Plan, "git_status", json!({"root": null})).await);
        let text = status["output"].as_str().unwrap();
        assert!(text.starts_with("## main") && text.contains(" M a.txt") && text.contains("?? c.txt"), "{text}");
        let diff = body(&call(&workspace, Mode::Plan, "git_diff", json!({"root": null, "path": null, "staged": false})).await);
        assert!(diff["output"].as_str().unwrap().contains("-one\n+two"), "{diff}");
        let none = body(&call(&workspace, Mode::Plan, "git_diff", json!({"root": null, "path": "b.txt", "staged": false})).await);
        assert!(none["message"].as_str().unwrap().contains("no changes"));
        git(&["add", "a.txt"]);
        let staged = body(&call(&workspace, Mode::Plan, "git_diff", json!({"root": null, "path": "a.txt", "staged": true})).await);
        assert!(staged["output"].as_str().unwrap().contains("+two"));
        // Asking changed nothing: the same files are staged and unstaged as before.
        let after = std::process::Command::new("git").arg("-C").arg(&project.0).args(["status", "--porcelain"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&after.stdout), "M  a.txt\n?? c.txt\n");
        assert!(
            call(&workspace, Mode::Plan, "git_diff", json!({"root": null, "path": "../x", "staged": false})).await.model.contains("outside the project")
        );
    }

    #[tokio::test]
    async fn a_guarded_file_is_asked_about_before_anything_of_it_is_read_or_quoted() {
        use super::super::{
            check,
            permission::{Decision, Effect, Rule},
        };
        let project = fixture("guarded");
        project.write(".env.example", "API_TOKEN=\n");
        project.write("deploy/.env.production", "API_TOKEN=parse_number\n");
        project.write("private/notes.md", "parse_number is secret here\n");
        let workspace = project.workspace();
        let decided = |workspace: &Workspace, name: &'static str, arguments: serde_json::Value| {
            let workspace = workspace.clone();
            async move { check(&workspace, Mode::Plan, name, &arguments.to_string()).await.unwrap_or_else(|refused| panic!("{}", refused.model)).decision() }
        };
        let read = |path: &str| json!({"root": null, "path": path, "start_line": null, "line_count": null});
        // Under the defaults an environment file asks, its template doesn't, and source never does.
        for (path, asks) in [(".env", true), ("deploy/.env.production", true), (".env.example", false), ("src/lib.rs", false)] {
            let decision = decided(&workspace, "read_file", read(path)).await;
            match asks {
                true => assert!(matches!(&decision, Decision::Ask(asking) if asking.items == [("read".to_string(), vec![path.to_string()])]), "{path}: {decision:?}"),
                false => assert_eq!(decision, Decision::Allow, "{path}"),
            }
        }
        // A search quotes only what may simply be read, and names what it left out.
        let found = body(&call(&workspace, Mode::Plan, "grep", json!({"root": null, "path": ".", "pattern": "parse_number", "glob": null, "literal": true})).await);
        let paths: Vec<&str> = found["matches"].as_array().unwrap().iter().map(|m| m["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["private/notes.md", "src/parser.rs", "tests/parser.rs", "tests/parser.rs"]);
        assert_eq!(found["not_searched"], json!([".env", "deploy/.env.production"]));
        assert!(!found.to_string().contains("API_TOKEN"), "{found}");
        // Pointed at the file itself, the search is a read of it: asked about as one.
        let grep_env = json!({"root": null, "path": ".env", "pattern": "TOKEN", "glob": null, "literal": true});
        assert!(matches!(decided(&workspace, "grep", grep_env.clone()).await, Decision::Ask(asking) if asking.items == [("read".to_string(), vec![".env".to_string()])]));
        assert_eq!(body(&call(&workspace, Mode::Plan, "grep", grep_env).await)["matches"][0]["text"], "API_TOKEN=parse_number", "and once allowed, answered");

        // The person's own rules: a folder closed outright, and the environment files opened.
        let rules = vec![Rule::new("read", "private/*", Effect::Deny), Rule::new("read", "*.env", Effect::Allow), Rule::new("grep", "*password*", Effect::Deny)];
        let ruled = with_rules(project.workspace(), rules);
        assert!(matches!(decided(&ruled, "read_file", read("private/notes.md")).await, Decision::Deny(blocked) if blocked.resource == "private/notes.md"));
        assert!(matches!(decided(&ruled, "list_directory", json!({"root": null, "path": "private", "cursor": null})).await, Decision::Allow));
        assert_eq!(decided(&ruled, "read_file", read(".env")).await, Decision::Allow);
        let found = body(&call(&ruled, Mode::Plan, "grep", json!({"root": null, "path": ".", "pattern": "parse_number", "glob": null, "literal": true})).await);
        let paths: Vec<&str> = found["matches"].as_array().unwrap().iter().map(|m| m["path"].as_str().unwrap()).collect();
        assert_eq!(paths, [".env", "src/parser.rs", "tests/parser.rs", "tests/parser.rs"]);
        assert_eq!(found["not_searched"], json!(["deploy/.env.production", "private/notes.md"]));
        // What is searched for and globbed for answers to rules of its own.
        let secret_search = json!({"root": null, "path": ".", "pattern": "db_password=", "glob": null, "literal": true});
        assert!(matches!(decided(&ruled, "grep", secret_search).await, Decision::Deny(blocked) if blocked.action == "grep"));
        assert_eq!(body(&call(&ruled, Mode::Plan, "read_file", read("private/notes.md")).await)["status"], "denied");

        // A diff quotes what changed: a guarded file's changes are left out and said to be.
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git").arg("-C").arg(&project.0).args(args).output().unwrap();
            assert!(done.status.success(), "{args:?}: {}", String::from_utf8_lossy(&done.stderr));
        };
        // The fixture's stand-in for Git's folder makes way for a real one.
        std::fs::remove_dir_all(project.0.join(".git")).unwrap();
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        git(&["add", "-f", ".env", "src", "private"]);
        git(&["commit", "-q", "-m", "first"]);
        project.write(".env", "API_TOKEN=changed-secret\n");
        project.write("src/lib.rs", "pub mod parser;\n");
        project.write("private/notes.md", "changed notes\n");
        let diff = body(&call(&workspace, Mode::Plan, "git_diff", json!({"root": null, "path": null, "staged": false})).await);
        let text = diff["output"].as_str().unwrap();
        assert!(text.contains("src/lib.rs") && text.contains("changed notes") && !text.contains("changed-secret"), "{text}");
        assert_eq!(diff["not_shown"], json!([".env"]));
        let diff = body(&call(&ruled, Mode::Plan, "git_diff", json!({"root": null, "path": null, "staged": false})).await);
        assert!(diff["output"].as_str().unwrap().contains("changed-secret") && !diff["output"].as_str().unwrap().contains("changed notes"), "{diff}");
        assert_eq!(diff["not_shown"], json!(["private/notes.md"]));
        // Asked for by name, the file's diff is a read of the file.
        assert!(matches!(decided(&workspace, "git_diff", json!({"root": null, "path": ".env", "staged": false})).await, Decision::Ask(_)));
    }

    #[tokio::test]
    async fn a_long_search_stops_when_told() {
        let project = Project::new("stop");
        for n in 0..3000 {
            project.write(&format!("d{}/f{n}.txt", n % 40), "haystack\n".repeat(200));
        }
        let workspace = project.workspace();
        let arguments = json!({"root": null, "path": ".", "pattern": "needle", "glob": null, "literal": true});
        let prepared = super::super::testing::ready(&workspace, Mode::Plan, "grep", arguments).await;
        let cancel = Cancel::default();
        cancel.cancel();
        let began = Instant::now();
        let stopped = prepared.run(&workspace, &cancel, &|_| {}).await;
        assert_eq!(stopped.status, Status::Cancelled);
        assert!(began.elapsed() < std::time::Duration::from_millis(500), "{:?}", began.elapsed());
    }
}
