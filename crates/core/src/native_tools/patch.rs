//! Changing several files at once: a patch that adds, updates, moves and
//! deletes files, in the format OpenCode and Codex use
//! (`packages/util/src/patch.ts`):
//!
//! ```text
//! *** Begin Patch
//! *** Add File: hello.txt
//! +Hello world
//! *** Update File: src/app.py
//! *** Move to: src/main.py
//! @@ def greet():
//! -print("Hi")
//! +print("Hello, world!")
//! *** Delete File: obsolete.txt
//! *** End Patch
//! ```
//!
//! Every file is found and every hunk placed before anything is written. The
//! whole patch is then made, or none of it: a write that fails part-way puts
//! back what was already done, and says so if even that can't be done.
use super::{
    Access, Checked, Output, Stage, Status, WRITE_BYTES, Workspace,
    edit::{replace, summary},
    paths::Target,
    permission::Request,
    revision,
};
use crate::agent::{FileDiff, Kind};
use serde::Deserialize;
use serde_json::json;
use std::io::Write;

/// The most files one patch may touch.
const FILES: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Args {
    root: Option<String>,
    patch: String,
}

/// One run of lines to find and what to put in their place.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Chunk {
    /// A line to find first; the hunk is looked for after it.
    pub context: Option<String>,
    pub old: Vec<String>,
    pub new: Vec<String>,
    /// The lines are at the very end of the file.
    pub eof: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Op {
    Add { path: String, content: String },
    Delete { path: String },
    Update { path: String, to: Option<String>, chunks: Vec<Chunk> },
}

fn boundary(line: &str) -> bool {
    line == "*** End Patch" || line.starts_with("*** Add File: ") || line.starts_with("*** Delete File: ") || line.starts_with("*** Update File: ")
}

/// Read a patch into what it does, or say which line is wrong and why.
pub(crate) fn parse(text: &str) -> Result<Vec<Op>, String> {
    let lines: Vec<&str> = text.trim().split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    if lines.first().map(|l| l.trim()) != Some("*** Begin Patch") {
        return Err("The first line of the patch must be `*** Begin Patch`.".into());
    }
    let end = lines.len() - 1;
    if end == 0 || lines[end].trim() != "*** End Patch" {
        return Err("The last line of the patch must be `*** End Patch`.".into());
    }
    let bad = |at: usize, why: String| Err(format!("Line {} of the patch (`{}`): {why}", at + 1, lines[at].trim()));
    let mut ops = Vec::new();
    let mut at = 1;
    while at < end {
        let header = lines[at].trim();
        if let Some(path) = header.strip_prefix("*** Add File: ").map(str::trim) {
            let mut content = String::new();
            at += 1;
            while at < end && !boundary(lines[at].trim()) {
                let Some(line) = lines[at].strip_prefix('+') else {
                    return bad(at, format!("every line of an added file starts with `+`, as in `+{}`", lines[at]));
                };
                content.push_str(line);
                content.push('\n');
                at += 1;
            }
            ops.push(Op::Add { path: path.to_string(), content });
            continue;
        }
        if let Some(path) = header.strip_prefix("*** Delete File: ").map(str::trim) {
            if at + 1 < end && !boundary(lines[at + 1].trim()) {
                return bad(at + 1, format!("a deletion of `{path}` has no lines of its own"));
            }
            ops.push(Op::Delete { path: path.to_string() });
            at += 1;
            continue;
        }
        if let Some(path) = header.strip_prefix("*** Update File: ").map(str::trim) {
            let header_at = at;
            at += 1;
            while at < end && lines[at].trim_end() == "*** End of File" {
                at += 1;
            }
            let mut to = None;
            if let Some(dest) = lines.get(at).map(|l| l.trim_end()).filter(|l| *l == "*** Move to:" || l.starts_with("*** Move to: ")) {
                let dest = dest.trim_start_matches("*** Move to:").trim();
                if dest.is_empty() {
                    return bad(at, format!("where `{path}` moves to is empty"));
                }
                to = Some(dest.to_string());
                at += 1;
            }
            let mut chunks: Vec<Chunk> = Vec::new();
            let mut after_eof = false;
            while at < end {
                let line = lines[at];
                let trimmed = line.trim_end();
                if after_eof {
                    if trimmed.is_empty() {
                        at += 1;
                        continue;
                    }
                    if trimmed == "@@" || trimmed.starts_with("@@ ") {
                        after_eof = false;
                    } else if boundary(trimmed) {
                        break;
                    } else {
                        return bad(at, "a hunk starts with a `@@` line".into());
                    }
                }
                if trimmed == "*** End of File" {
                    match chunks.last_mut() {
                        Some(chunk) if chunk.old.is_empty() && chunk.new.is_empty() => return bad(at, "the hunk has no lines".into()),
                        Some(chunk) => {
                            chunk.eof = true;
                            after_eof = true;
                        }
                        None => {}
                    }
                    at += 1;
                    continue;
                }
                if boundary(trimmed) {
                    break;
                }
                if trimmed == "@@" || trimmed.starts_with("@@ ") {
                    if chunks.last().is_some_and(|c| c.old.is_empty() && c.new.is_empty()) {
                        return bad(at, "the hunk before it has no lines".into());
                    }
                    chunks.push(Chunk { context: trimmed.strip_prefix("@@ ").map(str::to_string), ..Chunk::default() });
                    at += 1;
                    continue;
                }
                if chunks.is_empty() {
                    chunks.push(Chunk::default());
                }
                let chunk = chunks.last_mut().expect("one was just made");
                match line.chars().next() {
                    None => {
                        chunk.old.push(String::new());
                        chunk.new.push(String::new());
                    }
                    Some(' ') => {
                        chunk.old.push(line[1..].to_string());
                        chunk.new.push(line[1..].to_string());
                    }
                    Some('-') => chunk.old.push(line[1..].to_string()),
                    Some('+') => chunk.new.push(line[1..].to_string()),
                    _ => return bad(at, "every line of a hunk starts with ` ` (unchanged), `-` (removed) or `+` (added)".into()),
                }
                at += 1;
            }
            if chunks.is_empty() || chunks.last().is_some_and(|c| c.old.is_empty() && c.new.is_empty()) {
                return bad(header_at, format!("the update of `{path}` has no hunk"));
            }
            ops.push(Op::Update { path: path.to_string(), to, chunks });
            continue;
        }
        return bad(at, "expected `*** Add File: path`, `*** Update File: path` or `*** Delete File: path`".into());
    }
    if ops.is_empty() {
        return Err("The patch changes nothing.".into());
    }
    Ok(ops)
}

fn normalize(text: &str) -> String {
    text.trim()
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            c => c,
        })
        .collect()
}

/// Where `pattern` starts in `lines` at or after `start`: exactly first,
/// then ignoring trailing space, then all surrounding space, then typography.
fn seek(lines: &[&str], pattern: &[String], start: usize, eof: bool) -> Option<usize> {
    if pattern.is_empty() || pattern.len() > lines.len() {
        return None;
    }
    let comparisons: [&dyn Fn(&str, &str) -> bool; 4] =
        [&|a, b| a == b, &|a, b| a.trim_end() == b.trim_end(), &|a, b| a.trim() == b.trim(), &|a, b| normalize(a) == normalize(b)];
    let fits = |at: usize, same: &dyn Fn(&str, &str) -> bool| pattern.iter().enumerate().all(|(i, p)| same(lines[at + i], p));
    let last = lines.len() - pattern.len();
    if eof {
        return (last >= start).then(|| comparisons.iter().any(|same| fits(last, *same))).filter(|found| *found).map(|_| last);
    }
    comparisons.iter().find_map(|same| (start..=last).find(|at| fits(*at, *same)))
}

/// The file after the hunks, or why one couldn't be placed.
pub(crate) fn apply_chunks(path: &str, original: &str, chunks: &[Chunk]) -> Result<String, String> {
    let (bom, text) = match original.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, original),
    };
    let crlf = text.contains("\r\n");
    let plain = if crlf { text.replace("\r\n", "\n") } else { text.to_string() };
    let mut lines: Vec<&str> = plain.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let mut replacements: Vec<(usize, usize, Vec<String>)> = Vec::new();
    let mut from = 0;
    for chunk in chunks {
        if let Some(context) = &chunk.context {
            let found = seek(&lines, std::slice::from_ref(context), from, false).ok_or_else(|| format!("`{context}` wasn't found in `{path}`."))?;
            from = found + 1;
        }
        if chunk.old.is_empty() {
            replacements.push((lines.len(), 0, chunk.new.clone()));
            continue;
        }
        let (mut old, mut new) = (chunk.old.clone(), chunk.new.clone());
        let mut found = seek(&lines, &old, from, chunk.eof);
        if found.is_none() && old.last().is_some_and(String::is_empty) {
            old.pop();
            if new.last().is_some_and(String::is_empty) {
                new.pop();
            }
            found = seek(&lines, &old, from, chunk.eof);
        }
        let Some(at) = found else {
            return Err(format!(
                "These lines weren't found in `{path}`, so the hunk can't be placed. Read the file again and match it exactly:\n{}",
                chunk.old.join("\n")
            ));
        };
        replacements.push((at, old.len(), new));
        from = at + old.len();
    }
    replacements.sort_by_key(|(at, ..)| *at);
    let mut lines: Vec<String> = lines.into_iter().map(str::to_string).collect();
    for (at, remove, insert) in replacements.into_iter().rev() {
        lines.splice(at..at + remove, insert);
    }
    let mut after = lines.join("\n");
    after.push('\n');
    if crlf {
        after = after.replace('\n', "\r\n");
    }
    if bom {
        after.insert(0, '\u{feff}');
    }
    Ok(after)
}

/// One file the patch touches, found and not yet read.
enum Found {
    Add { target: Target, given: String, content: String },
    Delete { target: Target, given: String },
    Update { target: Target, given: String, to: Option<(Target, String)>, chunks: Vec<Chunk> },
}

pub(super) struct Draft {
    root: Option<String>,
    found: Vec<Found>,
}

pub(super) fn check(workspace: &Workspace, args: Args) -> Result<Checked, Output> {
    let ops = parse(&args.patch).map_err(|why| Output::error(format!("{why} Nothing was changed.")))?;
    if ops.len() > FILES {
        return Err(Output::error(format!("A patch may touch at most {FILES} files. Split it up.")));
    }
    let root = args.root.as_deref();
    let mut found = Vec::new();
    let mut touched: Vec<std::path::PathBuf> = Vec::new();
    let mut claim = |target: &Target| {
        if touched.contains(&target.path) {
            return Err(Output::error(format!("`{}` appears twice in the patch. Put all of a file's changes under one header.", target.shown)));
        }
        touched.push(target.path.clone());
        Ok(())
    };
    let file = |path: &str| -> Result<Target, Output> {
        let target = workspace.existing(root, path).map_err(Output::error)?;
        if target.path.is_dir() {
            return Err(Output::error(format!("`{}` is a directory.", target.shown)));
        }
        Ok(target)
    };
    for op in ops {
        match op {
            Op::Add { path, content } => {
                let target = workspace.vacant(root, &path).map_err(|why| Output::error(format!("{why} To change an existing file, use `*** Update File:`.")))?;
                if content.len() > WRITE_BYTES || content.contains('\0') {
                    return Err(Output::error(format!("`{}` would be too large, or isn't text.", target.shown)));
                }
                claim(&target)?;
                found.push(Found::Add { target, given: path, content });
            }
            Op::Delete { path } => {
                let target = file(&path)?;
                claim(&target)?;
                found.push(Found::Delete { target, given: path });
            }
            Op::Update { path, to, chunks } => {
                let target = file(&path)?;
                claim(&target)?;
                let to = match to {
                    Some(dest) => {
                        let moved = workspace.vacant(root, &dest).map_err(Output::error)?;
                        claim(&moved)?;
                        Some((moved, dest))
                    }
                    None => None,
                };
                found.push(Found::Update { target, given: path, to, chunks });
            }
        }
    }
    // Every file it would change, where it is and where it goes, is checked against the rules.
    let mut resources = Vec::new();
    let mut locations = Vec::new();
    for item in &found {
        let (target, to) = match item {
            Found::Add { target, .. } | Found::Delete { target, .. } => (target, None),
            Found::Update { target, to, .. } => (target, to.as_ref().map(|(t, _)| t)),
        };
        for target in std::iter::once(target).chain(to) {
            resources.extend(workspace.resources(target));
            locations.push(target.path.clone());
        }
    }
    resources.dedup();
    let count = found.len();
    let title = match &found[..] {
        [Found::Add { target, .. }] => format!("Create {}", target.shown),
        [Found::Delete { target, .. }] => format!("Delete {}", target.shown),
        [Found::Update { target, to: Some((to, _)), .. }] => format!("Move {} to {}", target.shown, to.shown),
        [Found::Update { target, .. }] => format!("Edit {}", target.shown),
        _ => format!("Patch {count} files"),
    };
    let kind = if found.iter().all(|f| matches!(f, Found::Delete { .. })) { Kind::Delete } else { Kind::Edit };
    Ok(Checked::new(title, kind, Access::Write, locations, vec![Request::new("edit", resources)], Stage::Patch(Draft { root: args.root, found })))
}

/// One step of a patch that has been worked out.
enum Step {
    /// Put `after` where the file is, or where nothing is when `before` is `None`.
    Write { target: Target, given: String, before: Option<Vec<u8>>, after: String },
    Delete { target: Target, given: String, before: Vec<u8> },
}

/// A patch ready to be made, all of it or none.
pub(super) struct Plan {
    root: Option<String>,
    steps: Vec<Step>,
    /// What the model is told of each file: its path, what was done, the lines changed.
    report: Vec<serde_json::Value>,
}

fn text_of(workspace: &Workspace, target: &Target) -> Result<(Vec<u8>, String), Output> {
    let shown = &target.shown;
    if workspace.unsaved(&target.path) {
        return Err(Output::failed(
            Status::Stale,
            format!("`{shown}` has unsaved changes in the user's editor, so the patch wasn't applied. Ask the user to save or discard them."),
        ));
    }
    let bytes = std::fs::read(&target.path).map_err(|e| Output::error(format!("`{shown}` couldn't be read: {}.", e.kind())))?;
    if bytes.len() > WRITE_BYTES || bytes.contains(&0) {
        return Err(Output::error(format!("`{shown}` is too large or not text, so it can't be patched.")));
    }
    let text = String::from_utf8(bytes.clone()).map_err(|_| Output::error(format!("`{shown}` is not UTF-8 text, so it can't be patched.")))?;
    Ok((bytes, text))
}

impl Draft {
    /// Read every file and place every hunk. One that doesn't fit stops the
    /// whole patch here, before anything is written.
    pub(super) fn prepare(self, workspace: &Workspace) -> Result<(Vec<FileDiff>, Plan), Output> {
        let mut steps = Vec::new();
        let mut diffs = Vec::new();
        let mut report = Vec::new();
        let nothing = |why: String| Output::error(format!("{why} Nothing was changed."));
        for item in self.found {
            match item {
                Found::Add { target, given, content } => {
                    diffs.push(FileDiff { path: target.path.clone(), old: None, new: content.clone() });
                    report.push(json!({ "path": target.shown, "action": "added", "lines_added": content.lines().count(), "lines_removed": 0, "revision": revision(content.as_bytes()) }));
                    steps.push(Step::Write { target, given, before: None, after: content });
                }
                Found::Delete { target, given } => {
                    let (bytes, text) = text_of(workspace, &target)?;
                    diffs.push(FileDiff { path: target.path.clone(), old: Some(text.clone()), new: String::new() });
                    report.push(json!({ "path": target.shown, "action": "deleted", "lines_added": 0, "lines_removed": text.lines().count() }));
                    steps.push(Step::Delete { target, given, before: bytes });
                }
                Found::Update { target, given, to, chunks } => {
                    let (bytes, text) = text_of(workspace, &target)?;
                    let after = apply_chunks(&target.shown, &text, &chunks).map_err(nothing)?;
                    if after.len() > WRITE_BYTES {
                        return Err(nothing(format!("`{}` would be too large after the patch.", target.shown)));
                    }
                    let (added, removed) = summary(&text, &after);
                    match to {
                        None => {
                            diffs.push(FileDiff { path: target.path.clone(), old: Some(text), new: after.clone() });
                            report.push(json!({ "path": target.shown, "action": "updated", "lines_added": added, "lines_removed": removed, "revision": revision(after.as_bytes()) }));
                            steps.push(Step::Write { target, given, before: Some(bytes), after });
                        }
                        Some((dest, dest_given)) => {
                            diffs.push(FileDiff { path: dest.path.clone(), old: Some(text.clone()), new: after.clone() });
                            diffs.push(FileDiff { path: target.path.clone(), old: Some(text), new: String::new() });
                            report.push(json!({ "path": dest.shown, "moved_from": target.shown, "action": "moved", "lines_added": added, "lines_removed": removed, "revision": revision(after.as_bytes()) }));
                            steps.push(Step::Write { target: dest, given: dest_given, before: None, after });
                            steps.push(Step::Delete { target, given, before: bytes });
                        }
                    }
                }
            }
        }
        Ok((diffs, Plan { root: self.root, steps, report }))
    }
}

impl Plan {
    pub(super) async fn apply(self, workspace: &Workspace) -> Output {
        let workspace = workspace.clone();
        tokio::task::spawn_blocking(move || self.write(&workspace))
            .await
            .unwrap_or_else(|_| Output::failed(Status::Unknown, "The patch stopped unexpectedly. Read the files to see what changed."))
    }

    fn write(self, workspace: &Workspace) -> Output {
        let root = self.root.as_deref();
        // Every file is checked again first: if any is not what the patch was worked out against, none is touched.
        for step in &self.steps {
            let (target, given, before) = match step {
                Step::Write { target, given, before, .. } => (target, given, before.as_deref()),
                Step::Delete { target, given, before } => (target, given, Some(before.as_slice())),
            };
            let stale = |why: String| Output::failed(Status::Stale, format!("{why} Nothing was changed. Read the files again and redo the patch."));
            match before {
                None => match workspace.vacant(root, given) {
                    Ok(now) if now.path == target.path => {}
                    _ => return stale(format!("Something is now at `{}`.", target.shown)),
                },
                Some(before) => {
                    match workspace.existing(root, given) {
                        Ok(now) if now.path == target.path => {}
                        _ => return stale(format!("`{}` is no longer the file the patch was worked out for.", target.shown)),
                    }
                    if workspace.unsaved(&target.path) {
                        return stale(format!("`{}` now has unsaved changes in the user's editor.", target.shown));
                    }
                    if std::fs::read(&target.path).ok().as_deref() != Some(before) {
                        return stale(format!("`{}` changed after the patch was worked out.", target.shown));
                    }
                }
            }
        }
        let mut done: Vec<&Step> = Vec::new();
        for step in &self.steps {
            let made = match step {
                Step::Write { target, before: Some(_), after, .. } => replace(&target.path, after.as_bytes()),
                Step::Write { target, before: None, after, .. } => (|| {
                    if let Some(parent) = target.path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&target.path)?;
                    file.write_all(after.as_bytes())?;
                    file.sync_all()
                })(),
                Step::Delete { target, .. } => std::fs::remove_file(&target.path),
            };
            if let Err(e) = made {
                let failed = match step {
                    Step::Write { target, .. } | Step::Delete { target, .. } => target.shown.clone(),
                };
                // Put back what was done, newest first.
                let mut left = Vec::new();
                for undone in done.into_iter().rev() {
                    let back = match undone {
                        Step::Write { target, before: Some(before), .. } => replace(&target.path, before),
                        Step::Write { target, before: None, .. } => std::fs::remove_file(&target.path),
                        Step::Delete { target, before, .. } => std::fs::write(&target.path, before),
                    };
                    if back.is_err() {
                        left.push(match undone {
                            Step::Write { target, .. } | Step::Delete { target, .. } => target.shown.clone(),
                        });
                    }
                }
                return match left.is_empty() {
                    true => Output::error(format!("`{failed}` couldn't be written ({}), so the patch was undone: nothing was changed.", e.kind())),
                    false => Output::failed(
                        Status::Unknown,
                        format!(
                            "`{failed}` couldn't be written ({}), and these files couldn't be put back as they were: {}. Read them to see where they stand, and tell the user.",
                            e.kind(),
                            left.join(", ")
                        ),
                    ),
                };
            }
            done.push(step);
        }
        let (added, removed) = self.report.iter().fold((0, 0), |(a, r), file| (a + file["lines_added"].as_u64().unwrap_or(0), r + file["lines_removed"].as_u64().unwrap_or(0)));
        let files = self.report.len();
        Output::ok(json!({ "files": self.report })).shown(format!(
            "Applied to {files} {}: +{added} −{removed}",
            if files == 1 { "file" } else { "files" }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Cancel, Mode, check as check_call,
        permission::{Decision, Effect, Rule},
        testing::{body as body_of, *},
    };
    use super::*;

    fn patch(body: &str) -> serde_json::Value {
        json!({"root": null, "patch": format!("*** Begin Patch\n{body}\n*** End Patch")})
    }

    #[test]
    fn a_patch_is_read_the_way_opencodes_parser_reads_it() {
        let ops = parse("*** Begin Patch\n*** Add File: hello.txt\n+Hello world\n+\n*** Update File: src/app.py\n*** Move to: src/main.py\n@@ def greet():\n-print(\"Hi\")\n+print(\"Hello, world!\")\n*** Delete File: obsolete.txt\n*** End Patch").unwrap();
        assert_eq!(
            ops,
            [
                Op::Add { path: "hello.txt".into(), content: "Hello world\n\n".into() },
                Op::Update {
                    path: "src/app.py".into(),
                    to: Some("src/main.py".into()),
                    chunks: vec![Chunk { context: Some("def greet():".into()), old: vec!["print(\"Hi\")".into()], new: vec!["print(\"Hello, world!\")".into()], eof: false }]
                },
                Op::Delete { path: "obsolete.txt".into() },
            ]
        );
        // CRLF patches, and a hunk with no `@@` of its own.
        assert_eq!(parse("*** Begin Patch\r\n*** Update File: a\r\n-x\r\n+y\r\n*** End Patch\r\n").unwrap().len(), 1);
        for (text, why) in [
            ("*** Update File: a\n-x\n+y\n*** End Patch", "first line"),
            ("*** Begin Patch\n*** Update File: a\n-x", "last line"),
            ("*** Begin Patch\n*** Add File: a\nno plus\n*** End Patch", "starts with `+`"),
            ("*** Begin Patch\n*** Delete File: a\n-x\n*** End Patch", "no lines of its own"),
            ("*** Begin Patch\n*** Update File: a\n*** End Patch", "no hunk"),
            ("*** Begin Patch\n*** Update File: a\n@@\n@@ b\n-x\n*** End Patch", "has no lines"),
            ("*** Begin Patch\n*** Update File: a\n-x\n?y\n*** End Patch", "every line of a hunk"),
            ("*** Begin Patch\n*** Rename File: a\n*** End Patch", "expected `*** Add File"),
            ("*** Begin Patch\n*** Update File: a\n*** Move to:\n-x\n*** End Patch", "moves to is empty"),
            ("*** Begin Patch\n*** End Patch", "changes nothing"),
        ] {
            let refused = parse(text).unwrap_err();
            assert!(refused.contains(why), "{text:?}: {refused}");
        }
    }

    #[test]
    fn hunks_are_placed_exactly_then_more_loosely_and_keep_the_files_endings() {
        let chunk = |context: Option<&str>, old: &[&str], new: &[&str]| Chunk {
            context: context.map(str::to_string),
            old: old.iter().map(|s| s.to_string()).collect(),
            new: new.iter().map(|s| s.to_string()).collect(),
            eof: false,
        };
        let file = "fn a() {\n    one();\n}\n\nfn b() {\n    one();\n}\n";
        // The context line picks which of two identical runs is meant.
        let after = apply_chunks("f.rs", file, &[chunk(Some("fn b() {"), &["    one();"], &["    two();"])]).unwrap();
        assert_eq!(after, "fn a() {\n    one();\n}\n\nfn b() {\n    two();\n}\n");
        // Trailing space, indentation and typographic quotes don't stop a match.
        let after = apply_chunks("f.rs", "say(\u{201C}hi\u{201D});  \n", &[chunk(None, &["  say(\"hi\");"], &["say(\"bye\");"])]).unwrap();
        assert_eq!(after, "say(\"bye\");\n");
        // A file with CRLF, a byte-order mark and no last newline keeps its CRLF and its mark.
        let after = apply_chunks("w.txt", "\u{feff}alpha\r\nbeta\r\ngamma", &[chunk(None, &["beta"], &["BETA", "delta"])]).unwrap();
        assert_eq!(after, "\u{feff}alpha\r\nBETA\r\ndelta\r\ngamma\r\n");
        // Lines only added go at the end; lines at the end can be pinned there.
        assert_eq!(apply_chunks("a", "x\n", &[chunk(None, &[], &["y"])]).unwrap(), "x\ny\n");
        let mut at_end = chunk(None, &["x"], &["z"]);
        at_end.eof = true;
        assert_eq!(apply_chunks("a", "x\ny\nx\n", &[at_end]).unwrap(), "x\ny\nz\n");
        let refused = apply_chunks("f.rs", file, &[chunk(None, &["nowhere();"], &["x"])]).unwrap_err();
        assert!(refused.contains("weren't found in `f.rs`") && refused.contains("nowhere();"), "{refused}");
        assert!(apply_chunks("f.rs", file, &[chunk(Some("fn c() {"), &["x"], &["y"])]).unwrap_err().contains("`fn c() {` wasn't found"));
    }

    #[tokio::test]
    async fn a_patch_adds_updates_moves_and_deletes_together_or_not_at_all() {
        let project = Project::new("patch");
        project.write("src/app.py", "def greet():\n    print(\"Hi\")\n");
        project.write("src/util.py", "X = 1\nY = 2\n");
        project.write("obsolete.txt", "old\n");
        let workspace = project.workspace();
        let body = "*** Add File: docs/hello.txt\n+Hello world\n*** Update File: src/app.py\n*** Move to: src/main.py\n@@ def greet():\n-    print(\"Hi\")\n+    print(\"Hello, world!\")\n*** Update File: src/util.py\n-Y = 2\n+Y = 3\n*** Delete File: obsolete.txt";
        let checked = check_call(&workspace, Mode::Build, "apply_patch", &patch(body).to_string()).await.unwrap();
        assert_eq!((checked.title.as_str(), checked.kind, checked.mutates()), ("Patch 4 files", Kind::Edit, true));
        // Every path the patch touches, the move's destination included, is what the rules are asked about: once.
        assert_eq!(checked.requests.len(), 1);
        assert_eq!(checked.requests[0].resources, ["docs/hello.txt", "src/app.py", "src/main.py", "src/util.py", "obsolete.txt"]);
        assert_eq!(checked.decision(), Decision::Allow);
        let prepared = checked.prepare(&workspace).await.unwrap_or_else(|e| panic!("{}", e.model));
        assert_eq!(prepared.diffs.len(), 5, "a move shows where it went and where it went from");
        assert!(project.0.join("obsolete.txt").exists() && !project.0.join("docs").exists(), "nothing happens before it runs");
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        let told = body_of(&done);
        assert_eq!(told["status"], "ok", "{told}");
        assert_eq!(told["files"].as_array().unwrap().iter().map(|f| f["action"].as_str().unwrap()).collect::<Vec<_>>(), ["added", "moved", "updated", "deleted"]);
        assert_eq!(project.read("docs/hello.txt"), "Hello world\n");
        assert_eq!(project.read("src/main.py"), "def greet():\n    print(\"Hello, world!\")\n");
        assert_eq!(project.read("src/util.py"), "X = 1\nY = 3\n");
        assert!(!project.0.join("src/app.py").exists() && !project.0.join("obsolete.txt").exists());
        assert!(done.shown.unwrap().starts_with("Applied to 4 files"));

        // One hunk that doesn't fit stops the whole patch before anything is written.
        let snapshot = || ["src/main.py", "src/util.py", "docs/hello.txt"].map(|p| project.read(p));
        let before = snapshot();
        let misfit = refused(&workspace, Mode::Build, "apply_patch", patch("*** Update File: src/util.py\n-Y = 3\n+Y = 4\n*** Update File: src/main.py\n-nowhere\n+x")).await;
        assert!(misfit.model.contains("weren't found") && misfit.model.contains("Nothing was changed"), "{}", misfit.model);
        assert_eq!(snapshot(), before);
        // So does a file that changed after the patch was worked out: checked again, all of them, first.
        let prepared = ready(&workspace, Mode::Build, "apply_patch", patch("*** Update File: src/util.py\n-Y = 3\n+Y = 4\n*** Add File: new.txt\n+n")).await;
        project.write("src/util.py", "X = 1\nY = 3\nZ = 9\n");
        let stale = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!(stale.status, Status::Stale);
        assert!(!project.0.join("new.txt").exists() && project.read("src/util.py").ends_with("Z = 9\n"));
        // Paths outside, twice over, onto a file, or from nowhere are refused up front.
        for (body, why) in [
            ("*** Add File: ../x.txt\n+x", "outside the project"),
            ("*** Add File: src/util.py\n+x", "already exists"),
            ("*** Delete File: gone.txt", "doesn't exist"),
            ("*** Update File: src/util.py\n-X = 1\n+X = 2\n*** Delete File: src/util.py", "appears twice"),
            ("*** Update File: src/util.py\n*** Move to: docs/hello.txt\n-X = 1\n+X = 2", "already exists"),
            ("*** Delete File: src", "is a directory"),
        ] {
            let no = refused(&workspace, Mode::Build, "apply_patch", patch(body)).await;
            assert!(no.model.contains(why), "{body}: {}", no.model);
        }
        // Plan changes nothing; a rule about any one path decides for the whole patch.
        let planned = check_call(&workspace, Mode::Plan, "apply_patch", &patch("*** Add File: p.txt\n+p").to_string()).await.unwrap();
        assert!(matches!(planned.decision(), Decision::Deny(_)), "Plan's own rules refuse an edit to the project");
        let ruled = with_rules(project.workspace(), vec![Rule::new("edit", "docs/*", Effect::Deny)]);
        let checked = check_call(&ruled, Mode::Build, "apply_patch", &patch("*** Update File: src/util.py\n-X = 1\n+X = 2\n*** Delete File: docs/hello.txt").to_string()).await.unwrap();
        assert!(matches!(checked.decision(), Decision::Deny(blocked) if blocked.resource == "docs/hello.txt"));
        let ruled = with_rules(project.workspace(), vec![Rule::new("edit", "src/main.py", Effect::Ask)]);
        let checked = check_call(&ruled, Mode::Build, "apply_patch", &patch("*** Update File: src/util.py\n*** Move to: src/main2.py\n-X = 1\n+X = 2").to_string()).await.unwrap();
        assert_eq!(checked.decision(), Decision::Allow, "neither the source nor the destination is the one that asks");
        let checked = check_call(&ruled, Mode::Build, "apply_patch", &patch("*** Update File: src/main.py\n*** Move to: src/other.py\n@@\n-def greet():\n+def hello():").to_string()).await.unwrap();
        assert!(matches!(checked.decision(), Decision::Ask(asking) if asking.items == [("edit".to_string(), vec!["src/main.py".to_string()])]), "the source of a move is checked");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_patch_that_fails_part_way_is_put_back() {
        use std::os::unix::fs::PermissionsExt;
        let project = Project::new("patch-rollback");
        project.write("a.txt", "one\n");
        project.write("locked/b.txt", "two\n");
        let workspace = project.workspace();
        let prepared = ready(&workspace, Mode::Build, "apply_patch", patch("*** Update File: a.txt\n-one\n+uno\n*** Add File: made.txt\n+m\n*** Update File: locked/b.txt\n-two\n+dos")).await;
        std::fs::set_permissions(project.0.join("locked"), std::fs::Permissions::from_mode(0o555)).unwrap();
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        std::fs::set_permissions(project.0.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(done.status == Status::Error && done.model.contains("the patch was undone: nothing was changed"), "{}", done.model);
        assert_eq!((project.read("a.txt").as_str(), project.read("locked/b.txt").as_str()), ("one\n", "two\n"));
        assert!(!project.0.join("made.txt").exists());
    }
}
