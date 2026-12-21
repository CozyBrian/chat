//! Discover Claude Code sessions and attach their replay to a Chat thread.
use super::*;
use crate::{agent::{Integrations, Reopen, ReplayUpdate, SavedSession}, icons::Glyph, menu::{Entry, Item}};

const PICKER: &str = "open-claude-session";
const TIMEOUT: Duration = Duration::from_secs(45);

enum Listing {
    Loading,
    Ready(Vec<SavedSession>),
    Failed(String),
}

impl Workspace {
    pub(super) fn open_claude_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(spec) = self.settings.agents.iter().find(|spec| spec.uses_claude_adapter()).cloned() else {
            self.show_toast("Claude Code isn't configured", Some("Add its ACP adapter in settings.json.".into()), None, cx);
            return;
        };
        let mut roots = self.current_project().roots();
        if roots.is_empty() {
            roots.push(Settings::scratch());
        }
        let listing = Rc::new(RefCell::new(Listing::Loading));
        let build = {
            let weak = cx.weak_entity();
            let listing = listing.clone();
            Rc::new(move |_: &App| match &*listing.borrow() {
                Listing::Loading => vec![Entry::Label("Reading Claude Code sessions…".into())],
                Listing::Failed(error) => vec![Entry::Item(Item::new("Couldn't list Claude Code sessions").description(error.clone()).disabled(true))],
                Listing::Ready(sessions) if sessions.is_empty() => vec![Entry::Label("No saved Claude Code sessions for this project".into())],
                Listing::Ready(sessions) => sessions.iter().map(|session| {
                    let name = session.title.as_deref().filter(|title| !title.trim().is_empty()).unwrap_or("Untitled session");
                    let folder = crate::model::tilde(&session.cwd);
                    let detail = session.updated_at.as_deref().and_then(parse_updated)
                        .map(|at| format!("{folder} · {}", at.with_timezone(&chrono::Local).format("%b %-d, %-I:%M %p")))
                        .unwrap_or(folder);
                    let weak = weak.clone();
                    let session = session.clone();
                    Entry::Item(Item::new(name.to_owned()).icon(Glyph::Claude).description(detail).on_click(move |window, cx| {
                        let _ = weak.update(cx, |s, cx| s.open_claude_session(session.clone(), window, cx));
                    }))
                }).collect(),
            })
        };
        let width = 460.;
        let at = point((window.viewport_size().width - px(width)) / 2., px(76.));
        self.open_popover(PICKER, at, Anchor::TopLeft, width, Some("Search this project’s Claude Code sessions…"), build, window, cx);
        let Some(menu) = self.popup.clone() else { return };
        cx.spawn(async move |this, cx| {
            let load = cx.background_executor().spawn(async move {
                let roots: Vec<_> = roots.into_iter().map(|root| root.canonicalize().unwrap_or(root)).collect();
                let mut sessions = crate::agent::list_sessions(spec).await?;
                sessions.retain(|session| {
                    let cwd = session.cwd.canonicalize();
                    let cwd = cwd.as_deref().unwrap_or(&session.cwd);
                    roots.iter().any(|root| cwd.starts_with(root))
                });
                Ok(sessions)
            });
            let timeout = cx.background_executor().timer(TIMEOUT);
            let result = match futures::future::select(load, timeout).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(_) => Err("Claude Code took too long to list its sessions.".to_owned()),
            };
            let _ = this.update(cx, |s, cx| {
                if s.popup.as_ref() != Some(&menu) {
                    return;
                }
                *listing.borrow_mut() = match result {
                    Ok(sessions) => Listing::Ready(sessions),
                    Err(error) => Listing::Failed(error),
                };
                menu.update(cx, |menu, cx| menu.refresh(cx));
                cx.notify();
            });
        }).detach();
    }

    fn open_claude_session(&mut self, session: SavedSession, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.claude_thread(&session.id) {
            self.reveal_thread(id, window, cx);
            return;
        }
        if self.claude_session_open.is_some() {
            self.show_toast("Already opening a Claude Code session", None, None, cx);
            return;
        }
        let Some(spec) = self.settings.agents.iter().find(|spec| spec.uses_claude_adapter()).cloned() else { return };
        let Some(folder) = session.cwd.canonicalize().ok().filter(|dir| dir.is_dir()) else {
            self.show_toast("Couldn't open Claude Code session", Some(format!("Folder unavailable: {}", session.cwd.display()).into()), None, cx);
            return;
        };
        let mut roots = vec![folder];
        for dir in &session.folders {
            if let Some(dir) = dir.canonicalize().ok().filter(|dir| dir.is_dir()) && !roots.contains(&dir) {
                roots.push(dir);
            }
        }
        self.next_thread += 1;
        let id = self.next_thread;
        let tool = crate::worktree_tool::socket().map(|s| crate::worktree_tool::args(s, id, &roots));
        let (commands, mut events, run) = crate::agent::connect_with(
            spec.clone(), session.cwd.clone(), roots[1..].to_vec(), Some(session.id.clone()),
            Vec::new(), tool, Some(side::thread_tag(id)), Reopen::Import,
        );
        self.show_toast("Opening Claude Code session…", None, None, cx);
        self.claude_session_open = Some(cx.spawn_in(window, async move |this, cx| {
            let driver = cx.background_executor().spawn(run);
            let result = {
                let load = std::pin::pin!(receive_history(&mut events));
                let timeout = cx.background_executor().timer(TIMEOUT);
                match futures::future::select(load, timeout).await {
                    futures::future::Either::Left((result, _)) => result,
                    futures::future::Either::Right(_) => Err("Claude Code took too long to load the session.".to_owned()),
                }
            };
            let _ = this.update_in(cx, |s, window, cx| {
                s.claude_session_open = None;
                let (history, ready, integrations) = match result {
                    Ok(loaded) => loaded,
                    Err(error) => return s.show_toast("Couldn't open Claude Code session", Some(error.into()), None, cx),
                };
                let Some(agent) = s.settings.agents.iter().position(|agent| *agent == spec) else {
                    return s.show_toast("Claude Code configuration changed", Some("Open the session again to use the new configuration.".into()), None, cx);
                };
                let project = if roots == [Settings::scratch()] {
                    0
                } else {
                    s.same_project(&roots).unwrap_or_else(|| s.add_project_folders(roots, "", cx))
                };
                if let Some(existing) = s.claude_thread(&session.id) {
                    drop(driver);
                    if let Some((project, index)) = s.thread_at(existing) {
                        s.select_project(project, cx);
                        if s.current_thread().map(|thread| thread.id) != Some(existing) {
                            s.select_thread(index, cx);
                        }
                    }
                    return;
                }
                let listener = cx.spawn(async move |this, cx| {
                    while let Some(event) = events.next().await {
                        if this.update(cx, |s, cx| s.on_event(id, event, cx)).is_err() {
                            break;
                        }
                    }
                });
                let mut thread = Thread::new(id, agent);
                thread.title = session.title.filter(|title| !title.trim().is_empty()).unwrap_or_else(|| "Claude Code session".into()).into();
                thread.active_at = session.updated_at.as_deref().and_then(parse_updated).map(|date| date.timestamp_millis());
                thread.linked_session = true;
                thread.state = ThreadState::Done;
                thread.session = Some(Session { commands, _driver: driver, _listener: listener });
                thread.apply(Event::Replay(history));
                thread.apply(ready);
                thread.integrations = integrations;
                s.projects[project].threads.insert(0, thread);
                if s.project == project {
                    s.thread += 1;
                }
                s.live.push(id);
                s.select_project(project, cx);
                if s.current_thread().map(|thread| thread.id) != Some(id) {
                    s.select_thread(0, cx);
                }
                s.stop_idle_agents();
                s.composer.update(cx, |input, cx| input.focus(window, cx));
                s.save_soon(cx);
                s.show_toast("Claude Code session opened", None, None, cx);
            });
        }));
    }

    fn claude_thread(&self, session_id: &str) -> Option<usize> {
        self.projects.iter().flat_map(|p| &p.threads)
            .find(|t| t.session_id.as_deref() == Some(session_id)
                && self.settings.agents.get(t.agent).is_some_and(|spec| spec.uses_claude_adapter()))
            .map(|t| t.id)
    }
}

fn parse_updated(value: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(value).ok()
}

async fn receive_history(events: &mut futures::channel::mpsc::UnboundedReceiver<Event>) -> Result<(Vec<ReplayUpdate>, Event, Integrations), String> {
    let mut history = Vec::new();
    let mut integrations = Integrations::default();
    while let Some(event) = events.next().await {
        match event {
            Event::Replay(updates) => history = updates,
            Event::Integrations(reported) => integrations = reported,
            ready @ Event::Ready { history: crate::agent::History::Kept, .. } => return Ok((history, ready, integrations)),
            Event::Closed(Some(crate::agent::Failure::Other(message))) => return Err(message),
            Event::Closed(Some(crate::agent::Failure::SignedOut { command, .. })) => {
                return Err(command.map_or_else(|| "Sign in to Claude Code first.".to_string(), |command| format!("Sign in to Claude Code first: {command}")));
            }
            Event::Closed(None) | Event::Ready { .. } => break,
            _ => {}
        }
    }
    Err("The adapter didn't reopen the saved session.".into())
}
