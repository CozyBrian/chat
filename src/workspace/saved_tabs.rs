//! Tabs kept across launches: each project's tabs are noted in settings as
//! they change, and opened again the first time the project shows.
use super::*;
use crate::settings::{SavedTab, SavedTabKind, SavedTabs};

/// What of `tabs` can be opened again.
fn saved(tabs: &[Tab]) -> SavedTabs {
    let mut out = SavedTabs::default();
    for tab in tabs.iter().filter(|tab| !tab.preview) {
        let kind = match &tab.kind {
            TabKind::Chat => SavedTabKind::Chat,
            TabKind::File(path) => SavedTabKind::File(path.clone()),
            TabKind::GitDiff(path, staged) => SavedTabKind::GitDiff(path.clone(), *staged),
            TabKind::Terminal(cwd) => SavedTabKind::Terminal(cwd.clone()),
            TabKind::Commits(root) => SavedTabKind::Commits(root.clone()),
            _ => continue,
        };
        out.tabs.push(SavedTab { kind, pinned: tab.pinned });
    }
    out
}

impl Workspace {
    /// Note the current project's tabs in settings when they've changed, and
    /// write them out shortly after.
    pub(super) fn note_tabs(&mut self, cx: &mut Context<Self>) {
        let key = self.current_project().key();
        let now = saved(&self.tabs);
        // The chat alone is how a project starts: nothing to keep.
        let worth_keeping = now.tabs.iter().any(|t| t.kind != SavedTabKind::Chat);
        let before = self.settings.project_tabs.get(&key);
        if (worth_keeping && before == Some(&now)) || (!worth_keeping && before.is_none()) {
            return;
        }
        if worth_keeping {
            self.settings.project_tabs.insert(key, now);
        } else {
            self.settings.project_tabs.remove(&key);
        }
        if std::mem::replace(&mut self.tabs_saving, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let _ = this.update(cx, |s, _| {
                s.tabs_saving = false;
                let _ = s.settings.save();
            });
        })
        .detach();
    }

    /// Open the tabs the current project had last time, in their order, on
    /// the chat. Those whose files are gone are left out.
    pub(super) fn restore_tabs(&mut self, cx: &mut Context<Self>) {
        let Some(saved) = self.settings.project_tabs.get(&self.current_project().key()).cloned() else { return };
        let mut order = Vec::new();
        for tab in &saved.tabs {
            let kind = match &tab.kind {
                SavedTabKind::Chat => TabKind::Chat,
                SavedTabKind::File(path) if path.is_file() => TabKind::File(path.clone()),
                SavedTabKind::GitDiff(path, staged) if path.exists() => TabKind::GitDiff(path.clone(), *staged),
                SavedTabKind::Terminal(cwd) if cwd.is_dir() => TabKind::Terminal(cwd.clone()),
                SavedTabKind::Commits(root) if root.is_dir() => TabKind::Commits(root.clone()),
                _ => {
                    order.push(None);
                    continue;
                }
            };
            match &kind {
                TabKind::Chat => {}
                TabKind::Commits(root) => self.open_history(root.clone(), cx),
                _ => self.open(kind.clone(), cx),
            }
            if let Some(t) = self.tabs.iter_mut().find(|t| t.kind == kind && t.kind != TabKind::Chat) {
                t.pinned = tab.pinned;
            }
            order.push(Some(kind));
        }
        // Where each was: a terminal opens among the pinned, the rest at the end.
        let place = |kind: &TabKind| order.iter().position(|k| k.as_ref() == Some(kind)).unwrap_or(usize::MAX);
        self.tabs.sort_by_key(|t| place(&t.kind));
        self.active = self.tabs.iter().position(|t| t.kind == TabKind::Chat).unwrap_or(0);
        cx.notify();
    }
}
