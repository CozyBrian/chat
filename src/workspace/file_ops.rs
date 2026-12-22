//! Making, moving and deleting files from the Files page: a new file or
//! folder, named in a field floating by where it was asked for, rows dragged
//! onto another folder, and rows sent to the Trash. What's open follows a
//! move: tabs, editors (unsaved edits and all), open folders and language
//! servers take up the new path. What's open on a trashed file closes.
use super::ui::*;
use super::*;

/// A row of the Files page being dragged: to another folder, a window, Finder, or any app.
#[derive(Clone)]
pub(super) struct DraggedFile {
    pub path: PathBuf,
    pub name: SharedString,
    pub dir: bool,
}


/// To the Trash; tests delete outright rather than fill the real one.
fn trash(path: &Path) -> Result<(), String> {
    #[cfg(not(test))]
    return chat_core::trash::trash(path);
    #[cfg(test)]
    if path.is_dir() && !path.is_symlink() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }.map_err(|e| e.to_string())
}

impl Workspace {
    /// Ask before sending a file or folder of the Files page to the Trash.
    pub(super) fn confirm_trash(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // A project's own folder is removed from the rail, not thrown away.
        if self.current_project().roots().contains(&path) || std::fs::symlink_metadata(&path).is_err() {
            return;
        }
        let name = path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy());
        let unsaved = self.edits.iter().any(|(p, e)| e.dirty && p.starts_with(&path));
        let detail = match (path.is_dir() && !path.is_symlink(), unsaved) {
            (true, false) => chat_core::text!("Everything inside goes with it. You can get it back from the {TRASH}."),
            (true, true) => chat_core::text!("Everything inside goes with it, and unsaved edits to its files are lost. You can get the rest back from the {TRASH}."),
            (false, false) => chat_core::text!("You can get it back from the {TRASH}."),
            (false, true) => chat_core::text!("Your unsaved edits are lost. You can get the rest back from the {TRASH}."),
        };
        let answer = window.prompt(PromptLevel::Warning, &format!("Move “{name}” to the {}?", chat_core::platform::TRASH), Some(detail), &[chat_core::text!("Move to {TRASH}"), "Cancel"], cx);
        let at = window.mouse_position();
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |s, cx| s.trash_path(&path, at, cx));
            }
        })
        .detach();
    }

    /// Send `path` to the Trash, closing what was open on it or inside it.
    pub(super) fn trash_path(&mut self, path: &Path, at: Point<Pixels>, cx: &mut Context<Self>) {
        if let Err(e) = trash(path) {
            return self.notice(format!("Couldn't move to the {}: {e}", chat_core::platform::TRASH), at, cx);
        }
        // Dropped before anything closes: closing would save them, and write the file back.
        self.edits.retain(|p, _| !p.starts_with(path));
        let held: Vec<(usize, PathBuf)> = self.popouts.iter().flat_map(|w| w.tabs.iter().filter_map(|t| match t {
            super::detached::PopTab::File(p) if p.starts_with(path) => Some((w.id, p.clone())),
            _ => None,
        })).collect();
        for (window, file) in held {
            self.take_from_popout(window, &super::detached::PopTab::File(file), true, cx);
        }
        for i in (0..self.tabs.len()).rev() {
            if matches!(&self.tabs[i].kind, TabKind::File(p) if p.starts_with(path)) {
                let kind = self.tabs.remove(i).kind;
                if let TabKind::File(file) = &kind {
                    self.forget_file(file, cx);
                }
                if self.active >= i {
                    self.active = self.active.saturating_sub(1);
                }
            }
        }
        self.expanded.retain(|p| !p.starts_with(path));
        self.listings.retain(|p, _| !p.starts_with(path));
        // Its row goes at once; the read below settles the rest.
        if let Some(rows) = path.parent().and_then(|dir| self.listings.get_mut(dir)) {
            rows.retain(|e| e.path != path);
        }
        if self.file_selected.as_deref().is_some_and(|p| p.starts_with(path)) {
            self.file_selected = None;
        }
        self.refresh_listings(cx);
        self.refresh_git(cx);
        cx.notify();
    }

    /// Whether git ignores `path`, going by the row its folder lists for it.
    fn ignored_row(&self, path: &Path) -> bool {
        path.parent()
            .and_then(|parent| self.listings.get(parent))
            .and_then(|entries| entries.iter().find(|e| e.path == path))
            .is_some_and(|e| e.ignored)
    }

    /// Open `dir` and the folders above it in the Files page, reading any not
    /// listed yet, so what was just put there shows.
    pub(super) fn show_in_tree(&mut self, dir: &Path) {
        let roots = self.current_project().roots();
        let Some(root) = roots.iter().filter(|r| dir.starts_with(r)).max_by_key(|r| r.components().count()) else { return };
        let mut folders: Vec<&Path> = dir.ancestors().take_while(|d| d.starts_with(root)).collect();
        folders.reverse();
        for folder in folders {
            // A project's only folder is the page itself, always open.
            if folder != root || roots.len() > 1 {
                self.expanded.insert(folder.to_path_buf());
            }
            if !self.listings.contains_key(folder) {
                let ignored = self.ignored_row(folder);
                self.listings.insert(folder.to_path_buf(), list(folder, ignored));
            }
        }
    }

    /// Ask for a new file's name from the Files page's header: it goes beside
    /// the file showing, or at the top of the project.
    pub(super) fn new_file_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self.current_project().roots();
        let beside = match self.tabs.get(self.active).map(|t| &t.kind) {
            Some(TabKind::File(path)) => path.parent().filter(|dir| roots.iter().any(|r| dir.starts_with(r))).map(Path::to_path_buf),
            _ => None,
        };
        let Some(dir) = beside.or_else(|| roots.first().cloned()) else { return };
        self.start_create(dir, false, window.mouse_position(), window, cx);
    }

    /// Show the field a new file's (or folder's) name is typed in, at `position`.
    pub(super) fn start_create(&mut self, dir: PathBuf, folder: bool, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.creating = Some((dir, folder));
        self.create_position = position;
        self.create_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Make what was named, or drop it. A name may be a path ("ui/button.rs"):
    /// the folders on the way are made too. A name that can't be used keeps
    /// the field open and says why.
    pub(super) fn finish_create(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dir, folder)) = self.creating.take() else { return };
        let name = self.create_input.read(cx).value().trim().trim_end_matches('/').to_string();
        cx.notify();
        if !keep || name.is_empty() {
            self.composer.update(cx, |c, cx| c.focus(window, cx));
            return;
        }
        let at = self.create_position + point(px(0.), px(96.));
        let relative = Path::new(&name);
        let made = if !relative.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            Err("That name can't be used.".to_string())
        } else {
            let target = dir.join(relative);
            let made = if std::fs::symlink_metadata(&target).is_ok() {
                Err(std::io::Error::other(format!("{name} already exists.")))
            } else if folder {
                std::fs::create_dir_all(&target)
            } else {
                target.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::File::create_new(&target).map(|_| ()))
            };
            made.map(|()| target).map_err(|e| e.to_string())
        };
        let target = match made {
            Ok(target) => target,
            Err(why) => {
                self.creating = Some((dir, folder));
                return self.notice(why, at, cx);
            }
        };
        self.show_in_tree(if folder { &target } else { target.parent().unwrap_or(&dir) });
        self.refresh_listings(cx);
        if folder {
            self.composer.update(cx, |c, cx| c.focus(window, cx));
            self.refresh_git(cx);
            return;
        }
        // The new file opens, ready to type in.
        self.open(TabKind::File(target.clone()), cx);
        self.ensure_editor(&target, window, cx);
        match self.edits.get(&target) {
            Some(edit) => edit.input.update(cx, |input, cx| input.focus(window, cx)),
            None => self.composer.update(cx, |c, cx| c.focus(window, cx)),
        }
    }

    /// The field a new file's name is typed in, floating where it was asked for.
    pub(super) fn create_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let (place, folder) = match &self.creating {
            Some((dir, folder)) => (crate::model::folder_name(dir), *folder),
            None => (String::new(), false),
        };
        col()
            .id("create-file")
            .debug_selector(|| "create-file".into())
            .occlude()
            .w(px(260.))
            .p_2()
            .gap_1()
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(10.))
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|s, _, window, cx| s.finish_create(false, window, cx)))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    s.finish_create(false, window, cx);
                }
            }))
            // Taken here rather than from the field's own event: left to carry
            // on, the key would also type a line break into a field that stays
            // open when the name can't be used.
            .on_action(cx.listener(|s, _: &gpui_component::input::Enter, window, cx| s.finish_create(true, window, cx)))
            .child(label(colors, format!("New {} in {place}", if folder { "folder" } else { "file" })).px_1())
            .child(gpui_component::Sizable::small(gpui_component::input::Input::new(&self.create_input)))
            .child(label(colors, chat_core::text!("{} to create · Esc to cancel", keys("enter"))).px_1().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)))
            .into_any_element()
    }

    /// Move a file or folder dragged within the Files page into `dir`. Nothing
    /// there is replaced; dropped where it already is, nothing happens.
    pub(super) fn move_file(&mut self, source: PathBuf, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if source.parent() == Some(dir.as_path()) || dir.starts_with(&source) || !dir.is_dir() {
            return;
        }
        let point = window.mouse_position();
        // Files in windows of their own come back to tabs, which can follow.
        let windows: Vec<PathBuf> = self.popouts.iter().flat_map(|w| &w.tabs).filter_map(|t| match t {
            super::detached::PopTab::File(p) if p.starts_with(&source) => Some(p.clone()),
            _ => None,
        }).collect();
        let showing = self.tabs.get(self.active).map(|t| t.id);
        for path in windows {
            self.attach(path, cx);
        }
        if let Some(i) = showing.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            self.active = i;
        }
        // Edits that save themselves are written before the file goes; those
        // waiting for ⌘ S travel with their editor.
        if self.settings.save_mode != SaveMode::Manual {
            let dirty: Vec<PathBuf> = self.edits.iter().filter(|(p, e)| e.dirty && p.starts_with(&source)).map(|(p, _)| p.clone()).collect();
            for path in dirty {
                self.save_edit(&path, cx);
            }
        }
        let target = match crate::copy::move_into(&source, &dir) {
            Ok(target) => target,
            Err(e) => return self.notice(format!("Couldn't move: {e}"), point, cx),
        };
        self.show_in_tree(&dir);
        // Read now, so the moved folder's own rows know whether git ignores it.
        let ignored = self.ignored_row(&dir);
        self.listings.insert(dir.clone(), list(&dir, ignored));
        self.retarget(&source, &target, cx);
        self.refresh_listings(cx);
        self.refresh_git(cx);
        cx.notify();
    }

    /// What was at `old` is now at `new`, with everything inside it: open
    /// folders, tabs and what was read for them follow.
    fn retarget(&mut self, old: &Path, new: &Path, cx: &mut Context<Self>) {
        let moved = |path: &Path| {
            let rest = path.strip_prefix(old).ok()?;
            Some(if rest.as_os_str().is_empty() { new.to_path_buf() } else { new.join(rest) })
        };
        // Parents sort before what's in them, so each knows its row.
        let mut open: Vec<PathBuf> = self.expanded.iter().filter(|p| p.starts_with(old)).cloned().collect();
        open.sort();
        self.listings.retain(|dir, _| !dir.starts_with(old));
        for dir in open {
            self.expanded.remove(&dir);
            let Some(to) = moved(&dir) else { continue };
            let ignored = self.ignored_row(&to);
            self.listings.insert(to.clone(), list(&to, ignored));
            self.expanded.insert(to);
        }
        let mut files = Vec::new();
        for tab in &mut self.tabs {
            if let TabKind::File(path) = &mut tab.kind
                && let Some(to) = moved(path)
            {
                files.push((std::mem::replace(path, to.clone()), to));
            }
        }
        for (from, to) in files {
            if let Some(file) = self.files.remove(&from) {
                self.files.insert(to.clone(), file);
            }
            if let Some(hunks) = self.hunks_open.remove(&from) {
                self.hunks_open.insert(to.clone(), hunks);
            }
            if let Some(line) = self.cursor_line.remove(&panes::LineSource::File(from.clone())) {
                self.cursor_line.insert(panes::LineSource::File(to.clone()), line);
            }
            self.media.remove(&from);
            self.file_git.remove(&from);
            self.retarget_edit(&from, &to, cx);
            // A diff still open on the old path keeps its server's copy.
            if !self.tabs.iter().any(|t| matches!(&t.kind, TabKind::Diff(p) | TabKind::GitDiff(p, _) if p == &from)) {
                self.lsp_close(&from, cx);
            }
            self.lsp_open(&to, cx);
            self.load_file(to, cx);
        }
    }
}
