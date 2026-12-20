//! Changing the project's files: one exact replacement in a file that was
//! read, or a new file where nothing is. The change is worked out whole
//! before it is made, shown as it is made, and made only if the file is
//! still what it was worked out against.
use super::{Access, Action, Checked, Output, Stage, Status, WRITE_BYTES, Workspace, paths::Target, permission::Request, revision};
use crate::agent::{FileDiff, Kind};
use serde::Deserialize;
use serde_json::json;
use std::{io::Write, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditArgs {
    root: Option<String>,
    path: String,
    expected_revision: String,
    old_text: String,
    new_text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteArgs {
    root: Option<String>,
    path: String,
    /// The revision read_file returned, for a file that is there; `None` for a new one.
    expected_revision: Option<String>,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateArgs {
    root: Option<String>,
    path: String,
    content: String,
}

/// A change that has been worked out and not yet made.
pub(super) struct Change {
    target: Target,
    /// What was asked for, to find the same place again when it is made.
    given: (Option<String>, String),
    /// The file as the change was worked out against it; `None` for a new file.
    before: Option<Vec<u8>>,
    after: String,
}

/// How many lines a change adds and takes away.
pub(super) fn summary(old: &str, new: &str) -> (usize, usize) {
    let diff = similar::TextDiff::from_lines(old, new);
    diff.iter_all_changes().fold((0, 0), |(added, removed), change| match change.tag() {
        similar::ChangeTag::Insert => (added + 1, removed),
        similar::ChangeTag::Delete => (added, removed + 1),
        similar::ChangeTag::Equal => (added, removed),
    })
}

const REREAD: &str = "Read the file again with read_file and make the edit against what it returns.";

/// An edit whose file has been found and not yet read.
pub(super) struct Draft {
    target: Target,
    how: How,
}

/// What an edit does to the file it is worked out against.
enum How {
    /// One exact piece of text for another.
    Replace(EditArgs),
    /// The whole file for new content.
    Whole(WriteArgs),
}

pub(super) fn edit(workspace: &Workspace, args: EditArgs) -> Result<Checked, Output> {
    let target = workspace.existing(args.root.as_deref(), &args.path).map_err(Output::error)?;
    let shown = target.shown.clone();
    if target.path.is_dir() {
        return Err(Output::error(format!("`{shown}` is a directory.")));
    }
    // Working out the change reads the file, and making it writes it.
    let resources = workspace.resources(&target);
    let requests = vec![Request::new("read", resources.clone()), Request::new("edit", resources)];
    Ok(Checked::new(format!("Edit {shown}"), Kind::Edit, Access::Write, vec![target.path.clone()], requests, Stage::Edit(Draft { target, how: How::Replace(args) })))
}

/// Put new content in place of a whole file, or in a new one. A file that
/// is there is replaced only if it is still the revision that was read.
pub(super) fn write(workspace: &Workspace, args: WriteArgs) -> Result<Checked, Output> {
    if args.content.len() > WRITE_BYTES || args.content.contains('\0') {
        return Err(Output::error("The content is too large to write in one file, or isn't text."));
    }
    let there = std::fs::symlink_metadata(workspace.root(args.root.as_deref()).map_err(Output::error)?.path.join(args.path.trim())).is_ok();
    if !there {
        if args.expected_revision.as_deref().is_some_and(|r| !r.trim().is_empty()) {
            return Err(Output::failed(Status::Stale, format!("`{}` doesn't exist any more, so there is no revision to replace. Read the folder again.", args.path)));
        }
        return create(workspace, CreateArgs { root: args.root, path: args.path, content: args.content });
    }
    let target = workspace.existing(args.root.as_deref(), &args.path).map_err(Output::error)?;
    if target.path.is_dir() {
        return Err(Output::error(format!("`{}` is a directory.", target.shown)));
    }
    if args.expected_revision.as_deref().is_none_or(|r| r.trim().is_empty()) {
        return Err(Output::error(format!(
            "`{}` already exists. Read it first and pass the revision read_file returned as expected_revision to replace it.",
            target.shown
        )));
    }
    let requests = vec![Request::new("edit", workspace.resources(&target))];
    Ok(Checked::new(format!("Write {}", target.shown), Kind::Edit, Access::Write, vec![target.path.clone()], requests, Stage::Edit(Draft { target, how: How::Whole(args) })))
}

impl Draft {
    /// Read the file and make the change in memory: the diff to show, and
    /// the change ready to be written.
    pub(super) fn prepare(self, workspace: &Workspace) -> Result<(Vec<FileDiff>, Change), Output> {
        let Draft { target, how } = self;
        let shown = target.shown.clone();
        if workspace.unsaved(&target.path) {
            return Err(Output::failed(
                Status::Stale,
                format!("`{shown}` has unsaved changes in the user's editor, so it wasn't touched. Ask the user to save or discard them, then read it again."),
            ));
        }
        let bytes = std::fs::read(&target.path).map_err(|e| Output::error(format!("`{shown}` couldn't be read: {}.", e.kind())))?;
        if bytes.len() > WRITE_BYTES {
            return Err(Output::error(format!("`{shown}` is too large to edit this way.")));
        }
        let Ok(old) = String::from_utf8(bytes.clone()) else {
            return Err(Output::error(format!("`{shown}` is not UTF-8 text, so it can't be edited this way.")));
        };
        if bytes.contains(&0) {
            return Err(Output::error(format!("`{shown}` is a binary file, so it can't be edited this way.")));
        }
        let current = revision(&bytes);
        let expected = match &how {
            How::Replace(args) => args.expected_revision.trim(),
            How::Whole(args) => args.expected_revision.as_deref().unwrap_or_default().trim(),
        };
        if expected != current {
            return Err(Output::failed(Status::Stale, format!("`{shown}` has changed since it was read (it is now revision {current}). {REREAD}")));
        }
        let args = match how {
            How::Replace(args) => args,
            How::Whole(args) => {
                if args.content == old {
                    return Err(Output::error(format!("`{shown}` already has exactly this content, so there is nothing to change.")));
                }
                let diffs = vec![FileDiff { path: target.path.clone(), old: Some(old), new: args.content.clone() }];
                return Ok((diffs, Change { target, given: (args.root, args.path), before: Some(bytes), after: args.content }));
            }
        };
        if args.old_text.is_empty() {
            return Err(Output::error("old_text is empty. Give the exact text to replace."));
        }
        if args.old_text == args.new_text {
            return Err(Output::error("old_text and new_text are the same, so there is nothing to change."));
        }
        // A file that ends its lines with CRLF keeps doing so: text given with
        // bare line feeds is matched, and written, in the file's own endings.
        let crlf = old.contains("\r\n") && !args.old_text.contains('\r');
        let (find, replace) = if crlf {
            (args.old_text.replace('\n', "\r\n"), args.new_text.replace("\r\n", "\n").replace('\n', "\r\n"))
        } else {
            (args.old_text, args.new_text)
        };
        match old.matches(&find).count() {
            0 => return Err(Output::error(format!("old_text was not found in `{shown}`. It must match the file exactly, including indentation. {REREAD}"))),
            1 => {}
            n => return Err(Output::error(format!("old_text appears {n} times in `{shown}`. Include more of the surrounding lines so it matches exactly once."))),
        }
        let after = old.replacen(&find, &replace, 1);
        if after.len() > WRITE_BYTES {
            return Err(Output::error("The file would be too large after this edit."));
        }
        let diffs = vec![FileDiff { path: target.path.clone(), old: Some(old), new: after.clone() }];
        Ok((diffs, Change { target, given: (args.root, args.path), before: Some(bytes), after }))
    }
}

pub(super) fn create(workspace: &Workspace, args: CreateArgs) -> Result<Checked, Output> {
    let target = workspace.vacant(args.root.as_deref(), &args.path).map_err(Output::error)?;
    if args.content.len() > WRITE_BYTES {
        return Err(Output::error("The content is too large to write in one file."));
    }
    if args.content.contains('\0') {
        return Err(Output::error("The content isn't text."));
    }
    let shown = target.shown.clone();
    let requests = vec![Request::new("edit", workspace.resources(&target))];
    let diffs = vec![FileDiff { path: target.path.clone(), old: None, new: args.content.clone() }];
    let action = Action::Edit(Change { target: target.clone(), given: (args.root, args.path), before: None, after: args.content });
    Ok(Checked::new(format!("Create {shown}"), Kind::Edit, Access::Write, vec![target.path], requests, Stage::Ready { diffs, action }))
}

impl Change {
    /// Make the change that was shown, if the file is still the one it was
    /// shown against. The write itself is never cut short: it is small, and
    /// half of it would be worse than either all or none.
    pub(super) async fn apply(self, workspace: &Workspace) -> Output {
        let workspace = workspace.clone();
        tokio::task::spawn_blocking(move || self.write(&workspace))
            .await
            .unwrap_or_else(|_| Output::failed(Status::Unknown, "The write stopped unexpectedly. Read the file to see whether it changed."))
    }

    fn write(self, workspace: &Workspace) -> Output {
        let shown = self.target.shown.clone();
        // Everything is checked again: time has passed, perhaps a question's
        // worth, and the file, a link on the way to it or an editor may have
        // changed meanwhile.
        let stale = |why: String| Output::failed(Status::Stale, format!("{why} Nothing was written. {REREAD}"));
        let Some(before) = &self.before else { return self.write_new(workspace) };
        match workspace.existing(self.given.0.as_deref(), &self.given.1) {
            Ok(now) if now.path == self.target.path => {}
            _ => return stale(format!("`{shown}` is no longer the file the change was shown for.")),
        }
        if workspace.unsaved(&self.target.path) {
            return stale(format!("`{shown}` now has unsaved changes in the user's editor."));
        }
        match std::fs::read(&self.target.path) {
            Ok(now) if now == *before => {}
            _ => return stale(format!("`{shown}` changed after the edit was worked out.")),
        }
        if let Err(e) = replace(&self.target.path, self.after.as_bytes()) {
            return Output::error(format!("`{shown}` couldn't be written: {}. Nothing was changed.", e.kind()));
        }
        let (added, removed) = summary(&String::from_utf8_lossy(before), &self.after);
        Output::ok(json!({ "path": shown, "revision": revision(self.after.as_bytes()), "lines_added": added, "lines_removed": removed }))
            .shown(format!("Applied: +{added} −{removed}"))
    }

    fn write_new(self, workspace: &Workspace) -> Output {
        let shown = self.target.shown.clone();
        match workspace.vacant(self.given.0.as_deref(), &self.given.1) {
            Ok(now) if now.path == self.target.path => {}
            Ok(_) => return Output::failed(Status::Stale, format!("`{shown}` no longer leads where it did. Nothing was written.")),
            Err(why) => return Output::failed(Status::Stale, format!("{why} Nothing was written.")),
        }
        let written = (|| {
            if let Some(parent) = self.target.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Only ever a new file: this fails rather than write over anything, a link included.
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&self.target.path)?;
            file.write_all(self.after.as_bytes())?;
            file.sync_all()
        })();
        match written {
            Ok(()) => {
                Output::ok(json!({ "path": shown, "revision": revision(self.after.as_bytes()), "lines_added": self.after.lines().count(), "lines_removed": 0 }))
                    .shown(format!("Created: {} lines", self.after.lines().count()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Output::failed(Status::Stale, format!("`{shown}` was created by something else meanwhile. Nothing was written."))
            }
            Err(e) => Output::error(format!("`{shown}` couldn't be created: {}.", e.kind())),
        }
    }
}

/// Put `bytes` in place of the file at `path`, all at once: written beside
/// it, then moved over it, so a failure part-way leaves the file as it was.
/// The file keeps its permissions.
pub(super) fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let folder = path.parent().ok_or(std::io::ErrorKind::NotFound)?;
    let name = path.file_name().ok_or(std::io::ErrorKind::NotFound)?.to_string_lossy();
    let beside = folder.join(format!(".{name}.chat-{}-{}.tmp", std::process::id(), rand::random::<u32>()));
    let written = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&beside)?;
        file.write_all(bytes)?;
        file.set_permissions(std::fs::metadata(path)?.permissions())?;
        file.sync_all()?;
        std::fs::rename(&beside, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    written
}

/// What a tool card says once its change has been undone.
pub const UNDONE: &str = "Undone.";

/// Put the files a change touched back as they were, if each is still
/// exactly as the change left it: an edit's file holds its new text, a new
/// file is still there unchanged, a deleted file is still gone. One that
/// has moved on since (edited by hand, by the agent, unsaved in an editor)
/// stops the whole undo before anything is touched. Returns how many files
/// were put back.
pub fn undo(diffs: &[FileDiff], buffers: Option<&dyn super::Buffers>) -> Result<usize, String> {
    let name = |path: &Path| path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    for diff in diffs {
        let deleted = diff.new.is_empty() && diff.old.is_some();
        let now = std::fs::read(&diff.path).ok();
        let as_left = match (&now, deleted) {
            (None, true) => true,
            (Some(now), _) => *now == diff.new.as_bytes(),
            (None, false) => false,
        };
        if !as_left {
            return Err(format!("`{}` has changed since, so nothing was undone.", name(&diff.path)));
        }
        if buffers.is_some_and(|b| b.unsaved(&diff.path)) {
            return Err(format!("`{}` has unsaved changes in an editor, so nothing was undone.", name(&diff.path)));
        }
    }
    // Newest first, so a file the change moved is put back before the place it moved from.
    for diff in diffs.iter().rev() {
        let done = match &diff.old {
            None => std::fs::remove_file(&diff.path),
            Some(old) if diff.new.is_empty() && !diff.path.exists() => {
                diff.path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&diff.path, old))
            }
            Some(old) => replace(&diff.path, old.as_bytes()),
        };
        done.map_err(|e| format!("`{}` couldn't be put back ({}). Check it by hand.", name(&diff.path), e.kind()))?;
    }
    Ok(diffs.len())
}

#[cfg(test)]
mod tests {
    use super::super::{
        Cancel, Mode, Prepared, Unsaved, check,
        permission::{Decision, Effect, Rule},
        testing::{self, *},
    };
    use super::*;
    use std::sync::Arc;

    async fn ready(workspace: &Workspace, name: &str, arguments: serde_json::Value) -> Prepared {
        testing::ready(workspace, Mode::Build, name, arguments).await
    }

    fn edit_of(project: &Project, path: &str, old: &str, new: &str) -> serde_json::Value {
        json!({"root": null, "path": path, "expected_revision": revision(&std::fs::read(project.0.join(path)).unwrap()), "old_text": old, "new_text": new})
    }

    #[tokio::test]
    async fn an_edit_is_shown_whole_then_made_exactly_as_shown() {
        let project = Project::new("edit");
        let source = "fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\nfn sub(a: i32, b: i32) -> i32 {\n    a - b\n}\n";
        let path = project.write("src/math.rs", source);
        let workspace = project.workspace();

        let prepared = ready(
            &workspace,
            "edit_file",
            edit_of(&project, "src/math.rs", "fn add(a: i32, b: i32) -> i32 {\n    a - b", "fn add(a: i32, b: i32) -> i32 {\n    a + b"),
        )
        .await;
        // Nothing has happened yet: the change is there to look at.
        assert_eq!(project.read("src/math.rs"), source);
        let fixed = source.replacen("a - b", "a + b", 1);
        assert_eq!(prepared.diffs, [FileDiff { path: path.clone(), old: Some(source.into()), new: fixed.clone() }]);
        assert_eq!(prepared.title, "Edit src/math.rs");
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!(project.read("src/math.rs"), fixed, "what was shown is what was written");
        let told = body(&done);
        assert_eq!(
            (&told["status"], &told["revision"], &told["lines_added"], &told["lines_removed"]),
            (&json!("ok"), &json!(revision(fixed.as_bytes())), &json!(1), &json!(1))
        );
        assert!(std::fs::read_dir(project.0.join("src")).unwrap().count() == 1, "no temporary file is left behind");

        // Calls that can't be shown as one exact change are refused with what to do, and write nothing.
        for (arguments, expect) in [
            (edit_of(&project, "src/math.rs", "a - b\n}\n\nfn nothing", "x"), "was not found"),
            (edit_of(&project, "src/math.rs", "a: i32", "a: i64"), "appears 2 times"),
            (edit_of(&project, "src/math.rs", "a + b", "a + b"), "nothing to change"),
            (edit_of(&project, "src/math.rs", "", "x"), "old_text is empty"),
            (
                json!({"root": null, "path": "src/math.rs", "expected_revision": revision(source.as_bytes()), "old_text": "a + b", "new_text": "a * b"}),
                "has changed since it was read",
            ),
            (json!({"root": null, "path": "src/none.rs", "expected_revision": "x", "old_text": "a", "new_text": "b"}), "doesn't exist"),
            (json!({"root": null, "path": "../math.rs", "expected_revision": "x", "old_text": "a", "new_text": "b"}), "outside the project"),
        ] {
            let refused = refused(&workspace, Mode::Build, "edit_file", arguments).await;
            assert!(refused.model.contains(expect), "{expect}: {}", refused.model);
        }
        assert_eq!(project.read("src/math.rs"), fixed);
    }

    #[tokio::test]
    async fn an_edit_says_what_it_needs_before_the_file_is_opened() {
        let project = Project::new("edit-policy");
        project.write("src/a.rs", "one\n");
        project.write(".env", "TOKEN=abc\n");
        project.write("vendor/lib.rs", "x\n");
        let rules = vec![Rule::new("edit", "vendor/*", Effect::Deny), Rule::new("edit", "*.lock", Effect::Ask)];
        let workspace = with_rules(project.workspace(), rules);
        let checked = |path: &str, revision: &str| {
            let arguments = json!({"root": null, "path": path, "expected_revision": revision, "old_text": "nothing like this", "new_text": "x"});
            let workspace = workspace.clone();
            async move { check(&workspace, Mode::Build, "edit_file", &arguments.to_string()).await.unwrap_or_else(|refused| panic!("{}", refused.model)) }
        };
        // An ordinary file: reading and changing it are both allowed, so nothing is asked.
        let plain = checked("src/a.rs", "wrong").await;
        assert!(plain.mutates() && plain.title == "Edit src/a.rs");
        assert_eq!(plain.requests.iter().map(|r| (r.action.as_str(), r.resources.clone())).collect::<Vec<_>>(), [("read", vec!["src/a.rs".to_string()]), ("edit", vec!["src/a.rs".to_string()])]);
        assert_eq!(plain.decision(), Decision::Allow);
        // An environment file: the question is about reading it, so it comes before anything is read.
        let secret = checked(".env", "wrong").await;
        let Decision::Ask(asking) = secret.decision() else { panic!("{:?}", secret.decision()) };
        assert_eq!((asking.items.clone(), asking.save.clone()), (vec![("read".to_string(), vec![".env".to_string()])], vec![("read".to_string(), ".env".to_string())]));
        assert!(secret.asks_first(&asking));
        assert_eq!(secret.question(&asking), "Read `.env`? “Allow always” saves read `.env` for this project.");
        // A rule that denies is the answer before the file is looked at: a wrong revision never gets to say so.
        let Decision::Deny(blocked) = checked("vendor/lib.rs", "wrong").await.decision() else { panic!() };
        assert_eq!((blocked.action.as_str(), blocked.resource.as_str()), ("edit", "vendor/lib.rs"));
        let told = body(&Output::blocked(&blocked));
        assert_eq!((&told["status"], &told["blocked"]["rule"]["resource"], &told["blocked"]["rule"]["effect"]), (&json!("denied"), &json!("vendor/*"), &json!("deny")));
        // A new file needs only the right to change the project; a question about that waits for the diff.
        let made = check(&workspace, Mode::Build, "create_file", &json!({"root": null, "path": "Cargo.lock", "content": "x"}).to_string()).await.unwrap();
        let Decision::Ask(asking) = made.decision() else { panic!() };
        assert!(!made.asks_first(&asking) && made.question(&asking).starts_with("Change `Cargo.lock`?"));
        // Plan changes nothing, whatever the rules say.
        let plan = check(&workspace, Mode::Plan, "edit_file", &json!({"root": null, "path": "src/a.rs", "expected_revision": "x", "old_text": "one", "new_text": "two"}).to_string()).await;
        assert!(matches!(plan.unwrap().decision(), Decision::Deny(blocked) if blocked.text().contains("Plan mode doesn't edit the project")));
    }

    #[tokio::test]
    async fn a_file_that_changed_while_the_question_stood_is_left_alone() {
        let project = Project::new("stale");
        project.write("a.txt", "one\ntwo\n");
        let workspace = project.workspace();
        // Changed on disk by someone else after the diff was shown.
        let prepared = ready(&workspace, "edit_file", edit_of(&project, "a.txt", "one", "uno")).await;
        project.write("a.txt", "one\ntwo\nthree\n");
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!((done.status, project.read("a.txt").as_str()), (Status::Stale, "one\ntwo\nthree\n"));
        assert!(done.model.contains("Nothing was written") && done.model.contains("read_file"), "{}", done.model);

        // Typed into in an editor and not saved: not touched, before or after the question.
        let unsaved = Unsaved::default();
        let watched = Workspace { buffers: Some(Arc::new(unsaved.clone())), ..project.workspace() };
        let prepared = ready(&watched, "edit_file", edit_of(&project, "a.txt", "one", "uno")).await;
        unsaved.set(1, [project.0.join("a.txt")]);
        assert_eq!(prepared.run(&watched, &Cancel::default(), &|_| {}).await.status, Status::Stale);
        let refused = refused(&watched, Mode::Build, "edit_file", edit_of(&project, "a.txt", "one", "uno")).await;
        assert!(refused.status == Status::Stale && refused.model.contains("unsaved changes"));
        assert_eq!(project.read("a.txt"), "one\ntwo\nthree\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_path_swapped_for_a_link_or_a_folder_that_cant_be_written_changes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let project = Project::new("swap");
        let outside = Project::new("swap-outside");
        outside.write("victim.txt", "one\n");
        project.write("a.txt", "one\n");
        let workspace = project.workspace();
        let prepared = ready(&workspace, "edit_file", edit_of(&project, "a.txt", "one", "uno")).await;
        std::fs::remove_file(project.0.join("a.txt")).unwrap();
        std::os::unix::fs::symlink(outside.0.join("victim.txt"), project.0.join("a.txt")).unwrap();
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!((done.status, outside.read("victim.txt").as_str()), (Status::Stale, "one\n"), "{}", done.model);
        // The same for a new file whose place was taken by a link meanwhile.
        let prepared = ready(&workspace, "create_file", json!({"root": null, "path": "new.txt", "content": "mine\n"})).await;
        std::os::unix::fs::symlink(outside.0.join("made.txt"), project.0.join("new.txt")).unwrap();
        assert_eq!(prepared.run(&workspace, &Cancel::default(), &|_| {}).await.status, Status::Stale);
        assert!(!outside.0.join("made.txt").exists());

        // The disk says no: the file is as it was, and the answer says nothing was changed.
        project.write("locked/b.txt", "one\n");
        let prepared = ready(&workspace, "edit_file", edit_of(&project, "locked/b.txt", "one", "uno")).await;
        std::fs::set_permissions(project.0.join("locked"), std::fs::Permissions::from_mode(0o555)).unwrap();
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        std::fs::set_permissions(project.0.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(done.status == Status::Error && done.model.contains("Nothing was changed"), "{}", done.model);
        assert_eq!(project.read("locked/b.txt"), "one\n");
    }

    #[tokio::test]
    async fn line_endings_permissions_and_the_last_newline_are_kept() {
        let project = Project::new("endings");
        project.write("win.txt", "alpha\r\nbeta\r\ngamma");
        let workspace = project.workspace();
        // The model writes bare line feeds; the file keeps its CRLFs, and its missing last newline.
        let prepared = ready(&workspace, "edit_file", edit_of(&project, "win.txt", "alpha\nbeta", "alpha\nBETA\ndelta")).await;
        prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!(project.read("win.txt"), "alpha\r\nBETA\r\ndelta\r\ngamma");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = project.write("run.sh", "#!/bin/sh\necho one\n");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
            ready(&workspace, "edit_file", edit_of(&project, "run.sh", "one", "two")).await.run(&workspace, &Cancel::default(), &|_| {}).await;
            assert_eq!(std::fs::metadata(&script).unwrap().permissions().mode() & 0o777, 0o750);
            assert_eq!(project.read("run.sh"), "#!/bin/sh\necho two\n");
        }
        project.write("data.bin", [1_u8, 0, 2, 3]);
        let binary = refused(&workspace, Mode::Build, "edit_file", edit_of(&project, "data.bin", "\u{1}", "x")).await;
        assert!(binary.model.contains("binary file"), "{}", binary.model);
    }

    #[tokio::test]
    async fn a_whole_file_is_replaced_only_at_the_revision_that_was_read() {
        let project = Project::new("write");
        project.write("a.txt", "one\ntwo\n");
        let workspace = project.workspace();
        let write = |path: &str, revision: Option<String>, content: &str| json!({"root": null, "path": path, "expected_revision": revision, "content": content});
        let read = revision(b"one\ntwo\n");
        let prepared = ready(&workspace, "write_file", write("a.txt", Some(read.clone()), "uno\n")).await;
        assert_eq!((prepared.title.as_str(), prepared.mutates()), ("Write a.txt", true));
        assert_eq!(prepared.diffs[0].old.as_deref(), Some("one\ntwo\n"));
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!((done.status, project.read("a.txt").as_str()), (Status::Ok, "uno\n"));
        assert_eq!(body(&done)["revision"], revision(b"uno\n"));
        // Without the revision, or with an old one, nothing is written over.
        for (revision, expect) in [(None, "Read it first"), (Some(read.clone()), "has changed since it was read")] {
            let refused = refused(&workspace, Mode::Build, "write_file", write("a.txt", revision, "x")).await;
            assert!(refused.model.contains(expect), "{}", refused.model);
        }
        assert_eq!(project.read("a.txt"), "uno\n");
        // A new file is written where nothing is, and a revision for one that isn't there is stale.
        let made = call(&workspace, Mode::Build, "write_file", write("dir/new.txt", None, "fresh\n")).await;
        assert_eq!((made.status, project.read("dir/new.txt").as_str()), (Status::Ok, "fresh\n"));
        assert_eq!(refused(&workspace, Mode::Build, "write_file", write("gone.txt", Some("abc".into()), "x")).await.status, Status::Stale);
        // Its rule is the edit rule; Plan has no such tool.
        let ruled = with_rules(project.workspace(), vec![Rule::new("edit", "*.txt", Effect::Deny)]);
        let checked = check(&ruled, Mode::Build, "write_file", &write("a.txt", Some(revision(b"uno\n")), "x").to_string()).await.unwrap();
        assert!(matches!(checked.decision(), Decision::Deny(_)));
        assert!(matches!(check(&workspace, Mode::Plan, "write_file", &write("b.txt", None, "x").to_string()).await.unwrap().decision(), Decision::Deny(_)));
    }

    #[tokio::test]
    async fn an_applied_change_is_undone_only_while_its_files_are_as_it_left_them() {
        let project = Project::new("undo");
        project.write("a.txt", "one\n");
        project.write("gone.txt", "bye\n");
        let workspace = project.workspace();
        let patch = json!({"root": null, "patch": "*** Begin Patch\n*** Update File: a.txt\n-one\n+uno\n*** Add File: new.txt\n+fresh\n*** Delete File: gone.txt\n*** End Patch"});
        let prepared = ready(&workspace, "apply_patch", patch).await;
        let diffs = prepared.diffs.clone();
        assert_eq!(prepared.run(&workspace, &Cancel::default(), &|_| {}).await.status, Status::Ok);
        // Edited by hand since: nothing is touched.
        project.write("a.txt", "uno\nmine\n");
        assert!(undo(&diffs, None).unwrap_err().contains("`a.txt` has changed since"));
        assert!(project.0.join("new.txt").exists() && !project.0.join("gone.txt").exists());
        // Unsaved in an editor: nothing is touched either.
        project.write("a.txt", "uno\n");
        let unsaved = Unsaved::default();
        unsaved.set(1, [project.0.join("a.txt")]);
        assert!(undo(&diffs, Some(&unsaved)).unwrap_err().contains("unsaved"));
        // As it was left: every file goes back.
        assert_eq!(undo(&diffs, None), Ok(3));
        assert_eq!((project.read("a.txt").as_str(), project.read("gone.txt").as_str()), ("one\n", "bye\n"));
        assert!(!project.0.join("new.txt").exists());
        // And not twice.
        assert!(undo(&diffs, None).is_err());
    }

    #[tokio::test]
    async fn a_new_file_is_only_ever_new() {
        let project = Project::new("create");
        project.write("there.txt", "mine\n");
        let workspace = project.workspace();
        let prepared = ready(&workspace, "create_file", json!({"root": null, "path": "src/deep/new.rs", "content": "pub fn one() -> u8 {\n    1\n}\n"})).await;
        assert!(!project.0.join("src").exists(), "nothing is made before the answer");
        assert_eq!(prepared.diffs, [FileDiff { path: project.0.join("src/deep/new.rs"), old: None, new: "pub fn one() -> u8 {\n    1\n}\n".into() }]);
        assert_eq!(prepared.title, "Create src/deep/new.rs");
        let done = prepared.run(&workspace, &Cancel::default(), &|_| {}).await;
        assert_eq!((done.status, project.read("src/deep/new.rs").as_str()), (Status::Ok, "pub fn one() -> u8 {\n    1\n}\n"));
        // An existing file is never written over: not when asked, and not if it appears before the write.
        let exists = refused(&workspace, Mode::Build, "create_file", json!({"root": null, "path": "there.txt", "content": "yours"})).await;
        assert!(exists.model.contains("already exists"));
        let prepared = ready(&workspace, "create_file", json!({"root": null, "path": "race.txt", "content": "agent\n"})).await;
        project.write("race.txt", "person\n");
        assert_eq!(prepared.run(&workspace, &Cancel::default(), &|_| {}).await.status, Status::Stale);
        assert_eq!((project.read("race.txt").as_str(), project.read("there.txt").as_str()), ("person\n", "mine\n"));
        for closed in [".git/hooks/pre-commit", "../escape.txt", "keys/id_rsa"] {
            assert!(check(&workspace, Mode::Build, "create_file", &json!({"root": null, "path": closed, "content": "x"}).to_string()).await.is_err(), "{closed}");
        }
    }
}
