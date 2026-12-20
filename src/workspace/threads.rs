//! The app's side of the thread tools (`thread_tool`): an agent's call to
//! list, read, message, wait on, stop or start threads, answered with JSON.
//! Threads are named by their saved row ids, which outlive a restart; the
//! agent's own thread is the one its tool server was started for.
use super::*;
use crate::agent::Role as SettingRole;
use crate::model::{Block, Sender};
use crate::thread_tool::{Context as ToolContext, NewThread, READ_MAX_BYTES, ReadView, SendMode, ThreadCall};
use crate::worktree_tool::{Answer, BrowserReply};
use serde_json::{Value, json};

/// An agent's `thread_wait`, answered when its thread's turn ends, when the
/// time runs out, or when the thread goes away.
pub(super) struct ThreadWait {
    pub(super) project: usize,
    pub(super) row: i64,
    pub(super) answer: Answer,
    pub(super) deadline: std::time::Instant,
    /// A `delegate_task` waiting on its child: answered with the task.
    pub(super) task: Option<i64>,
}

/// A thread's state, in the words the tools use.
pub(super) fn status(state: ThreadState) -> &'static str {
    match state {
        ThreadState::Running => "running",
        ThreadState::Waiting => "needs_person",
        ThreadState::Done => "finished",
        ThreadState::Idle => "idle",
        ThreadState::Failed => "failed",
    }
}

fn sender_json(from: &Sender) -> Value {
    match from {
        Sender::Person => json!("person"),
        Sender::Chat => json!("chat"),
        Sender::Thread { id, title } => json!({"threadId": id, "title": title}),
    }
}

/// `text` from character `offset`, cut to `max` characters: the piece, whether
/// more follows, and where the rest starts.
fn piece(text: &str, offset: usize, max: usize) -> (String, bool, Option<usize>) {
    let rest: String = text.chars().skip(offset).collect();
    match rest.char_indices().nth(max) {
        Some((end, _)) => (rest[..end].to_owned(), true, Some(offset + max)),
        None => (rest, false, None),
    }
}

/// Around the first place `needle` (lowercased) shows in `text`, at most 240 characters.
fn snippet(text: &str, needle: &str) -> String {
    let lower = text.to_lowercase();
    let at = lower.find(needle).unwrap_or(0);
    let start = text.char_indices().map(|(i, _)| i).take_while(|i| *i <= at).collect::<Vec<_>>();
    let from = start.len().saturating_sub(80);
    text.chars().skip(from).take(240).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One block as an item of `thread_read`, if the view shows it: its kind,
/// sender and text.
fn item(block: &Block, view: ReadView) -> Option<(&'static str, Value, String)> {
    let activity = view == ReadView::Activity;
    match block {
        Block::User(m) => Some(("user", sender_json(&m.from), m.text.to_string())),
        Block::Text(text) if !text.trim().is_empty() => Some(("assistant", json!("agent"), text.clone())),
        Block::Thought(text) if activity => Some(("thought", json!("agent"), text.clone())),
        Block::Tool(t) if activity => Some(("tool", json!("agent"), format!("{} ({:?})", t.title, t.status))),
        Block::Ask(a) if activity => Some(("question", json!("agent"), a.message.clone())),
        Block::Permission(p) if activity => Some(("permission", json!("agent"), p.title.clone())),
        Block::Notice(n) if activity => Some(("notice", json!("chat"), n.clone())),
        Block::Handoff { from, to, .. } if activity => Some(("handoff", json!("chat"), format!("Handed off from {from} to {to}."))),
        _ => None,
    }
}

impl Workspace {
    /// Answer a thread tool call from the agent of the thread with in-memory id `thread`.
    pub(super) fn on_thread_call(&mut self, thread: usize, call: ThreadCall, answer: Answer, cx: &mut Context<Self>) {
        let Some(caller) = self.thread_at(thread) else {
            let _ = answer.send(BrowserReply::error("The calling thread is gone."));
            return;
        };
        let reply = match call {
            ThreadCall::List { title_contains, statuses, include_children, limit, cursor } => {
                Ok(self.list_for_agent(caller, title_contains, &statuses, include_children, limit, cursor))
            }
            ThreadCall::Search { query, limit } => Ok(self.find_threads(caller, &query, limit)),
            ThreadCall::Read { thread, view, before, after, limit, max_chars_per_item, item, text_offset } => {
                self.read_for_agent(caller, thread, view, before, after, limit, max_chars_per_item, item, text_offset)
            }
            other => return self.on_thread_write(caller, other, answer, cx),
        };
        match reply {
            Ok(Some(value)) => {
                let _ = answer.send(BrowserReply::text(value.to_string()));
            }
            Ok(None) => {}
            Err(why) => {
                let _ = answer.send(BrowserReply::error(why));
            }
        }
    }

    /// Calls that change threads or wait on them.
    pub(super) fn on_thread_write(&mut self, caller: (usize, usize), call: ThreadCall, answer: Answer, cx: &mut Context<Self>) {
        let reply = match call {
            ThreadCall::Wait { thread, timeout_ms } => return self.wait_for(caller, thread, timeout_ms, answer, cx),
            ThreadCall::Send { thread, message, mode } => self.send_to(caller, thread, message, mode, cx),
            ThreadCall::Interrupt { thread, stop } => self.interrupt(caller, thread, stop),
            ThreadCall::Launch(spec) => self.launch(caller, &spec, cx),
            ThreadCall::Delegate(d) => return self.delegate(caller, d, answer, cx),
            ThreadCall::TaskStatus { task } => self.task_status(caller, task),
            ThreadCall::TaskCancel { task, .. } => self.task_cancel(caller, task),
            ThreadCall::Create { threads } => Ok(json!({
                "threads": threads.iter().map(|spec| self.launch(caller, spec, cx).unwrap_or_else(|why| json!({"error": why}))).collect::<Vec<_>>(),
            })),
            _ => Err("That thread tool isn't available yet.".to_owned()),
        };
        let _ = answer.send(match reply {
            Ok(value) => BrowserReply::text(value.to_string()),
            Err(why) => BrowserReply::error(why),
        });
        self.save_soon(cx);
        cx.notify();
    }

    /// The mode a thread runs in, or would reopen in; empty when nothing
    /// says, which ranks as nothing and so is reachable only at full access.
    pub(super) fn effective_mode(&self, t: &Thread) -> String {
        self.thread_mode(t).unwrap_or_default()
    }

    /// The thread an agent writes to: in its own project, not itself, no
    /// broader than its own mode, with the caller mid-turn (T3's live-caller
    /// check, so a stale session can't act).
    pub(super) fn reachable(&mut self, caller: (usize, usize), row: i64) -> Result<usize, String> {
        let me = &self.projects[caller.0].threads[caller.1];
        if !me.state.busy() {
            return Err("Only an agent mid-turn can act on other threads.".to_owned());
        }
        if me.stored == Some(row) {
            return Err("A thread can't send to itself.".to_owned());
        }
        let at = self.thread_by_row(caller.0, row).ok_or_else(|| format!("No thread {row} in this project."))?;
        let them = &self.projects[caller.0].threads[at];
        let (Some(my_agent), Some(their_agent)) = (self.settings.agents.get(me.agent), self.settings.agents.get(them.agent)) else {
            return Err("That thread's agent isn't configured.".to_owned());
        };
        let (mine, theirs) = (self.effective_mode(me), self.effective_mode(them));
        if !crate::rank::may_touch((my_agent, &mine), (their_agent, &theirs)) {
            return Err(format!("Thread {row} runs in mode {theirs}, which allows more than your mode, {mine}."));
        }
        Ok(at)
    }

    /// Who the caller is, as a sender.
    fn sender(&mut self, caller: (usize, usize)) -> Sender {
        let id = self.row_id(caller).unwrap_or_default();
        Sender::Thread { id, title: self.projects[caller.0].threads[caller.1].title.to_string() }
    }

    /// Deliver `message` to the thread at `at` as from `from`, starting its
    /// session if it has none. Says how it went: started, steered or queued.
    pub(super) fn deliver(&mut self, project: usize, at: usize, from: Sender, message: String, steer: bool, cx: &mut Context<Self>) -> &'static str {
        self.deliver_with(project, at, from, message.clone(), message, steer, cx)
    }
    /// `deliver`, with the agent sent `prompt` where the person sees `shown`.
    pub(super) fn deliver_with(&mut self, project: usize, at: usize, from: Sender, shown: String, prompt: String, steer: bool, cx: &mut Context<Self>) -> &'static str {
        if self.projects[project].threads[at].session.is_none() {
            self.connect(project, at, cx);
        }
        let t = &mut self.projects[project].threads[at];
        let busy = t.state.busy();
        t.submit_from(from, shown, prompt, steer);
        match (busy, steer) {
            (false, _) => "started",
            (true, true) => "steered",
            (true, false) => "queued",
        }
    }

    fn send_to(&mut self, caller: (usize, usize), row: i64, message: String, mode: SendMode, cx: &mut Context<Self>) -> Result<Value, String> {
        let at = self.reachable(caller, row)?;
        let t = &self.projects[caller.0].threads[at];
        let (busy, can_steer) = (t.state.busy(), t.ready && t.supports_steering);
        let steer = match mode {
            SendMode::Auto => busy && can_steer,
            SendMode::Queue => false,
            SendMode::Steer if !busy => return Err(format!("Thread {row} has no running turn to steer.")),
            SendMode::Steer if !can_steer => return Err(format!("Thread {row}'s agent can't be steered; send with mode queue.")),
            SendMode::Steer => true,
        };
        let from = self.sender(caller);
        let delivery = self.deliver(caller.0, at, from, message, steer, cx);
        self.resume_children(row, cx);
        Ok(json!({"threadId": row, "delivery": delivery, "status": status(self.projects[caller.0].threads[at].state)}))
    }

    /// `thread_launch`: a new thread in the sidebar, as `spec` asks.
    fn launch(&mut self, caller: (usize, usize), spec: &NewThread, cx: &mut Context<Self>) -> Result<Value, String> {
        // A thread with nothing in it isn't kept, and the person's next new
        // thread would take it over.
        if spec.message.as_deref().is_none_or(|m| m.trim().is_empty()) {
            return Err("A launched thread needs a `message`: its first message.".to_owned());
        }
        let (at, row) = self.new_thread_for(caller, spec, false, None, cx)?;
        let t = &self.projects[caller.0].threads[at];
        Ok(json!({
            "threadId": row,
            "title": t.title.to_string(),
            "agent": self.settings.agents.get(t.agent).map(|a| a.name.clone()),
            "mode": t.last_mode,
            "status": status(t.state),
        }))
    }

    /// A live setting with `role` for `agent`: the caller's own when it runs
    /// that agent, else any open session's on it.
    fn live_setting(&self, agent: usize, role: SettingRole, mine: &Thread) -> Option<crate::agent::Setting> {
        let of = |t: &Thread| t.settings.iter().find(|s| s.role == role).cloned();
        (mine.agent == agent)
            .then(|| of(mine))
            .flatten()
            .or_else(|| self.projects.iter().flat_map(|p| &p.threads).filter(|t| t.agent == agent).find_map(of))
    }

    /// Start a thread for the agent of the thread at `caller`, as `spec` asks:
    /// on the agent it names (else the caller's), on that agent's starting
    /// picks (the caller's own when it's the same agent), in a mode no broader
    /// than the caller's, then send it its first message as from the caller.
    /// Says where the thread is and its saved id.
    pub(super) fn new_thread_for(&mut self, caller: (usize, usize), spec: &NewThread, hidden: bool, parent: Option<i64>, cx: &mut Context<Self>) -> Result<(usize, i64), String> {
        let me = &self.projects[caller.0].threads[caller.1];
        if !me.state.busy() {
            return Err("Only an agent mid-turn can act on other threads.".to_owned());
        }
        let agents = &self.settings.agents;
        let agent = match spec.agent.as_deref().map(str::trim) {
            Some(name) => {
                let on = || agents.iter().filter(|a| self.settings.agent_enabled(a)).map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
                let found = agents.iter().position(|a| a.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("No agent {name}. Use one of: {}.", on()))?;
                // A provider turned off in Preferences isn't started, unless it is the caller's own.
                if found != me.agent && !self.settings.agent_enabled(&agents[found]) {
                    return Err(format!("{} is turned off in Preferences. Use one of: {}.", agents[found].name, on()));
                }
                found
            }
            None => me.agent,
        };
        let (Some(caller_spec), Some(target)) = (agents.get(me.agent), agents.get(agent)) else {
            return Err("That agent isn't configured.".to_owned());
        };
        let message = spec.message.as_deref().map(str::trim).filter(|m| !m.is_empty());
        if spec.context == ToolContext::Brief && message.is_none() {
            return Err("`context: brief` goes with a `message`.".to_owned());
        }
        let live_mode = self.live_setting(agent, SettingRole::Mode, me);
        let modes = live_mode.as_ref().map_or_else(|| crate::rank::known_modes(target), |s| s.choices.iter().map(|c| c.id.clone()).collect());
        let mode = crate::rank::child_mode((caller_spec, &self.effective_mode(me)), target, &modes, spec.mode.as_deref())?;
        let mut picks = if agent == me.agent { me.current_picks() } else { self.starting_picks(caller.0, agent) };
        if let Some(model) = spec.model.as_deref() {
            let live = self.live_setting(agent, SettingRole::Model, me);
            if let Some(s) = &live
                && !s.choices.iter().any(|c| c.id == model)
            {
                let names: Vec<&str> = s.choices.iter().map(|c| c.id.as_str()).collect();
                return Err(format!("{} has no model {model}. Use one of: {}.", target.name, names.join(", ")));
            }
            let id = live.map_or_else(|| "model".to_owned(), |s| s.id);
            picks.retain(|(i, _)| *i != id);
            picks.push((id, model.to_owned()));
        }
        // Under the marker that makes the session set the mode before the
        // first prompt, and refuse to run when the agent won't take it.
        let mode_id = live_mode.map(|s| s.id);
        picks.retain(|(i, _)| Some(i) != mode_id.as_ref() && i != crate::agent::MODE_PICK);
        if !mode.is_empty() {
            picks.push((crate::agent::MODE_PICK.to_owned(), mode.clone()));
        }
        let title = spec
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .or_else(|| message.and_then(|m| m.lines().next()))
            .map_or_else(|| "New thread".to_owned(), |t| t.chars().take(72).collect());
        let context = (spec.context == ToolContext::Brief).then(|| {
            let digest = crate::model::digest(&me.blocks, &me.plan, &caller_spec.name);
            format!("<context>\nThe thread that started this one, \"{}\", so far:\n\n{digest}\n</context>", me.title)
        });
        let root = parent.map(|p| me.root.unwrap_or(p));
        let from = self.sender(caller);
        self.next_thread += 1;
        let mut thread = Thread::new(self.next_thread, agent);
        thread.title = title.into();
        thread.picks = picks;
        thread.last_mode = (!mode.is_empty()).then_some(mode);
        thread.parent = parent;
        thread.root = root;
        thread.hidden = hidden;
        // At the end, so no index into the list moves; lists sort by activity.
        self.projects[caller.0].threads.push(thread);
        let at = self.projects[caller.0].threads.len() - 1;
        let Some(row) = self.row_id((caller.0, at)) else {
            self.projects[caller.0].threads.pop();
            return Err("Threads can't be saved right now.".to_owned());
        };
        if let Some(message) = message {
            let prompt = context.map_or_else(|| message.to_owned(), |c| format!("{c}\n\n{message}"));
            self.deliver_with(caller.0, at, from, message.to_owned(), prompt, false, cx);
        }
        Ok((at, row))
    }

    fn interrupt(&mut self, caller: (usize, usize), row: i64, stop: bool) -> Result<Value, String> {
        let at = self.reachable(caller, row)?;
        if stop {
            self.pause_children(row);
        }
        let t = &mut self.projects[caller.0].threads[at];
        if stop {
            t.queued.clear();
        }
        if !t.state.busy() {
            return Ok(json!({"threadId": row, "status": "no_active_run"}));
        }
        t.send(crate::agent::Command::Cancel);
        Ok(json!({"threadId": row, "status": "interrupt_requested"}))
    }

    /// What a finished wait answers: the thread's state now.
    fn wait_reply(&self, project: usize, row: i64, timed_out: bool) -> Option<Value> {
        let at = self.thread_by_row(project, row)?;
        let t = &self.projects[project].threads[at];
        Some(json!({"threadId": row, "status": status(t.state), "timedOut": timed_out}))
    }

    fn wait_for(&mut self, caller: (usize, usize), row: i64, timeout_ms: u64, answer: Answer, cx: &mut Context<Self>) {
        let Some(at) = self.thread_by_row(caller.0, row) else {
            let _ = answer.send(BrowserReply::error(format!("No thread {row} in this project.")));
            return;
        };
        if !self.projects[caller.0].threads[at].state.busy() {
            let reply = self.wait_reply(caller.0, row, false).unwrap_or_default();
            let _ = answer.send(BrowserReply::text(reply.to_string()));
            return;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let first = self.thread_waits.is_empty();
        self.thread_waits.push(ThreadWait { project: caller.0, row, answer, deadline, task: None });
        if first {
            self.watch_waits(cx);
        }
    }

    /// Open a wait, watching the clock if nothing else is.
    pub(super) fn add_wait(&mut self, wait: ThreadWait, cx: &mut Context<Self>) {
        let first = self.thread_waits.is_empty();
        self.thread_waits.push(wait);
        if first {
            self.watch_waits(cx);
        }
    }

    /// What a finished wait answers.
    fn wait_answer(&mut self, w: &ThreadWait, timed_out: bool) -> Value {
        match w.task {
            Some(task) => self.task_reply(task, timed_out),
            None => self.wait_reply(w.project, w.row, timed_out).unwrap_or_default(),
        }
    }

    /// While agents wait on threads, look a few times a second for one whose
    /// time is up or whose thread is gone. Turn ends answer at once
    /// (`on_turn_end`); this catches the rest without blocking anything.
    pub(super) fn watch_waits(&mut self, cx: &mut Context<Self>) {
        // Ticks from a clock thread of its own: the wall clock is what a wait's
        // deadline is in, and the thread ends once the ticks aren't wanted.
        let (tick, mut ticks) = futures::channel::mpsc::unbounded::<()>();
        std::thread::spawn(move || {
            while tick.unbounded_send(()).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
        cx.spawn(async move |this, cx| {
            while ticks.next().await.is_some() {
                let more = this.update(cx, |s, _| {
                    let now = std::time::Instant::now();
                    let waits = std::mem::take(&mut s.thread_waits);
                    for w in waits {
                        let gone = s.thread_by_row(w.project, w.row).is_none();
                        if gone {
                            let _ = w.answer.send(BrowserReply::error(format!("Thread {} no longer exists.", w.row)));
                        } else if now >= w.deadline {
                            let reply = s.wait_answer(&w, true);
                            let _ = w.answer.send(BrowserReply::text(reply.to_string()));
                        } else {
                            s.thread_waits.push(w);
                        }
                    }
                    !s.thread_waits.is_empty()
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// A thread's turn ended: end the task it was doing, answer the waits on
    /// it, then send what's owed: its result to its parent (unless a wait just
    /// took it), and its own children's results to it.
    pub(super) fn on_turn_end(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(at) = self.thread_at(id) else { return };
        let Some(row) = self.projects[at.0].threads[at.1].stored else { return };
        self.end_task(at);
        self.answer_waits(at.0, row, |_| true);
        if let Some(parent) = self.projects[at.0].threads[at.1].parent {
            self.deliver_owed(parent, cx);
        }
        self.deliver_owed(row, cx);
    }
    /// A thread stopped to ask the person: a hand-off waiting on it hears so.
    pub(super) fn on_needs_person(&mut self, id: usize) {
        let Some(at) = self.thread_at(id) else { return };
        let Some(row) = self.projects[at.0].threads[at.1].stored else { return };
        self.answer_waits(at.0, row, |w| w.task.is_some());
    }
    fn answer_waits(&mut self, project: usize, row: i64, which: impl Fn(&ThreadWait) -> bool) {
        let waits = std::mem::take(&mut self.thread_waits);
        for w in waits {
            if w.project == project && w.row == row && which(&w) {
                let reply = self.wait_answer(&w, false);
                let _ = w.answer.send(BrowserReply::text(reply.to_string()));
            } else {
                self.thread_waits.push(w);
            }
        }
    }

    /// Show the thread saved as row `row`, in whichever project it's in.
    pub(super) fn open_thread_row(&mut self, row: i64, cx: &mut Context<Self>) {
        let Some((p, i)) = self.thread_by_row_anywhere(row) else { return };
        self.select_project(p, cx);
        self.select_thread(i, cx);
        cx.notify();
    }

    /// Where the thread with in-memory id `id` is: project and position.
    pub(super) fn thread_at(&self, id: usize) -> Option<(usize, usize)> {
        self.projects.iter().enumerate().find_map(|(p, project)| project.threads.iter().position(|t| t.id == id).map(|i| (p, i)))
    }
    /// Where the thread saved as row `row` is, if it's in `project`.
    pub(super) fn thread_by_row(&self, project: usize, row: i64) -> Option<usize> {
        self.projects.get(project)?.threads.iter().position(|t| t.stored == Some(row))
    }
    /// The saved id agents know a thread by, given one now if it has none.
    pub(super) fn row_id(&mut self, at: (usize, usize)) -> Option<i64> {
        let reserved = match self.projects[at.0].threads[at.1].stored {
            Some(row) => return Some(row),
            None => self.store.as_mut()?.reserve_id(),
        };
        self.projects[at.0].threads[at.1].stored = Some(reserved);
        Some(reserved)
    }
    /// The saved id of the thread with in-memory id `id`.
    #[cfg(test)]
    pub(super) fn row_id_of(&mut self, id: usize) -> Option<i64> {
        let at = self.thread_at(id)?;
        self.row_id(at)
    }
    /// A thread's permission mode: the live one; with no session, the
    /// broadest of the last it reported and the one its picks put back when
    /// it reopens (picks are kept by setting id, so any value that ranks as
    /// one of the agent's modes counts).
    pub(super) fn thread_mode(&self, t: &Thread) -> Option<String> {
        if let Some(live) = t.settings.iter().find(|s| s.role == SettingRole::Mode) {
            return Some(live.current.clone());
        }
        let agent = self.settings.agents.get(t.agent);
        let saved = t.last_mode.iter().chain(t.picks.iter().map(|(_, v)| v));
        let ranked = saved.clone().filter_map(|m| Some((crate::rank::rank(agent?, m)?, m))).max_by_key(|(r, _)| *r).map(|(_, m)| m.clone());
        ranked.or_else(|| t.last_mode.clone()).or_else(|| t.picks.iter().find(|(id, _)| id == crate::agent::MODE_PICK).map(|(_, v)| v.clone()))
    }
    /// A thread as `thread_list` shows it.
    fn thread_json(&mut self, at: (usize, usize)) -> Value {
        let row = self.row_id(at);
        let t = &self.projects[at.0].threads[at.1];
        json!({
            "id": row,
            "title": t.title.to_string(),
            "status": status(t.state),
            "agent": self.settings.agents.get(t.agent).map(|a| a.name.clone()),
            "mode": self.thread_mode(t),
            "parentThreadId": t.parent,
            "queued": t.queued.len(),
        })
    }

    fn list_for_agent(&mut self, caller: (usize, usize), title: Option<String>, statuses: &[String], children: bool, limit: usize, cursor: Option<String>) -> Option<Value> {
        let title = title.map(|t| t.to_lowercase());
        let picked: Vec<usize> = self.projects[caller.0]
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.is_blank() || t.id == self.projects[caller.0].threads[caller.1].id)
            .filter(|(_, t)| children || !t.hidden)
            .filter(|(_, t)| title.as_ref().is_none_or(|q| t.title.to_lowercase().contains(q)))
            .filter(|(_, t)| statuses.is_empty() || statuses.iter().any(|s| s == status(t.state)))
            .map(|(i, _)| i)
            .collect();
        let skip: usize = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
        let total = picked.len();
        let page: Vec<Value> = picked.iter().skip(skip).take(limit).map(|&i| self.thread_json((caller.0, i))).collect();
        let next = (skip + page.len() < total).then(|| (skip + page.len()).to_string());
        Some(json!({"currentThreadId": self.row_id(caller), "threads": page, "nextCursor": next, "total": total}))
    }

    fn find_threads(&mut self, caller: (usize, usize), query: &str, limit: usize) -> Option<Value> {
        let needle = query.to_lowercase();
        let mut matches: Vec<Value> = Vec::new();
        let mut unloaded = Vec::new();
        for i in 0..self.projects[caller.0].threads.len() {
            if matches.len() >= limit {
                break;
            }
            let t = &self.projects[caller.0].threads[i];
            if t.hidden || t.is_blank() {
                continue;
            }
            let title = t.title.to_string();
            let hit = if title.to_lowercase().contains(&needle) {
                Some(("title", snippet(&title, &needle)))
            } else if t.unloaded {
                unloaded.push(i);
                None
            } else {
                t.blocks.iter().rev().find_map(|b| match b {
                    Block::User(m) if m.text.to_lowercase().contains(&needle) => Some(("user", snippet(&m.text, &needle))),
                    Block::Text(text) if text.to_lowercase().contains(&needle) => Some(("assistant", snippet(text, &needle))),
                    _ => None,
                })
            };
            if let Some((source, snippet)) = hit {
                let row = self.row_id((caller.0, i));
                matches.push(json!({"threadId": row, "title": title, "source": source, "snippet": snippet}));
            }
        }
        // Threads put away aren't in memory: their saved text is searched instead.
        if !unloaded.is_empty() && matches.len() < limit && let Some(store) = &self.store {
            let key = store::search_key(&self.projects[caller.0]);
            let rows: Vec<(i64, usize)> = unloaded.iter().filter_map(|&i| self.projects[caller.0].threads[i].stored.map(|r| (r, i))).collect();
            if let Ok(found) = store::search(store.path(), &key, query) {
                for (row, _, text) in found {
                    if matches.len() >= limit {
                        break;
                    }
                    if let Some(&(_, i)) = rows.iter().find(|(r, _)| *r == row)
                        && !matches.iter().any(|m| m["threadId"] == row)
                    {
                        let title = self.projects[caller.0].threads[i].title.to_string();
                        matches.push(json!({"threadId": row, "title": title, "source": "message", "snippet": snippet(&text, &needle)}));
                    }
                }
            }
        }
        Some(json!({"matches": matches}))
    }

    #[allow(clippy::too_many_arguments)]
    fn read_for_agent(
        &mut self,
        caller: (usize, usize),
        row: i64,
        view: ReadView,
        before: Option<i64>,
        after: Option<i64>,
        limit: usize,
        max_chars: usize,
        only: Option<i64>,
        text_offset: Option<usize>,
    ) -> Result<Option<Value>, String> {
        let at = self.thread_by_row(caller.0, row).ok_or_else(|| format!("No thread {row} in this project."))?;
        if let Some(store) = &self.store {
            store.load_blocks(&mut self.projects[caller.0].threads[at]);
        }
        let detail = self.thread_json((caller.0, at));
        let t = &self.projects[caller.0].threads[at];
        if view == ReadView::Brief {
            let agent = self.settings.agents.get(t.agent).map_or("the agent", |a| a.name.as_str());
            let brief: String = crate::model::digest(&t.blocks, &t.plan, agent).chars().take(READ_MAX_BYTES - 2_000).collect();
            return Ok(Some(json!({"thread": detail, "brief": brief})));
        }
        let all: Vec<(i64, &'static str, Value, String)> =
            t.blocks.iter().enumerate().filter_map(|(i, b)| item(b, view).map(|(k, s, text)| (i as i64, k, s, text))).collect();
        let (picked, has_more): (Vec<_>, bool) = if let Some(position) = only {
            (all.into_iter().filter(|(p, ..)| *p == position).collect(), false)
        } else if let Some(after) = after {
            let later: Vec<_> = all.into_iter().filter(|(p, ..)| *p > after).collect();
            let more = later.len() > limit;
            (later.into_iter().take(limit).collect(), more)
        } else {
            let earlier: Vec<_> = all.into_iter().rev().filter(|(p, ..)| before.is_none_or(|b| *p < b)).collect();
            let more = earlier.len() > limit;
            (earlier.into_iter().take(limit).collect(), more)
        };
        let mut items: Vec<Value> = picked
            .iter()
            .map(|(position, kind, sender, text)| {
                let (text, cut, next) = piece(text, text_offset.filter(|_| only.is_some()).unwrap_or(0), max_chars);
                json!({"position": position, "kind": kind, "sender": sender, "text": text, "textTruncated": cut, "nextTextOffset": next})
            })
            .collect();
        let mut has_more = has_more;
        // Kept under the cap: the oldest items on the page go first, then the
        // last one left is cut shorter.
        let size = |items: &Vec<Value>| json!({"thread": detail, "items": items}).to_string().len() + 200;
        while size(&items) > READ_MAX_BYTES && items.len() > 1 {
            items.pop();
            has_more = true;
        }
        if size(&items) > READ_MAX_BYTES && let Some(last) = items.last_mut() {
            let text = last["text"].as_str().unwrap_or_default().to_owned();
            let keep = text.chars().count().saturating_sub(size(&vec![last.clone()]) - READ_MAX_BYTES + 100);
            last["text"] = json!(text.chars().take(keep).collect::<String>());
            last["textTruncated"] = json!(true);
        }
        let edge = items.last().and_then(|i| i["position"].as_i64());
        Ok(Some(json!({
            "thread": detail,
            "items": items,
            "hasMore": has_more,
            "earlierPosition": if after.is_none() { edge } else { None },
            "nextPosition": if after.is_some() { edge } else { None },
        })))
    }
}
