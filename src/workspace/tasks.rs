//! Hand-offs (`delegate_task`, `task_status`, `task_cancel`): an agent gives a
//! task to a child thread, left out of the sidebar, and hears back when it's
//! done. Ported from T3 Code's delegated tasks.
use super::threads::{ThreadWait, status};
use super::*;
use crate::model::{Block, Sender, TurnOutcome};
use crate::task::{Delivery, TaskStatus};
use crate::thread_tool::{Delegate, NEXT, NewThread};
use crate::worktree_tool::{Answer, BrowserReply};
use serde_json::{Value, json};

/// How much of the children's results a wake carries inline; past this, a
/// result is pointed to instead.
const WAKE_INLINE_BYTES: usize = 16 * 1024;

impl Workspace {
    pub(super) fn delegate(&mut self, caller: (usize, usize), d: Delegate, answer: Answer, cx: &mut Context<Self>) {
        let spec = NewThread {
            title: Some(d.title.clone().unwrap_or_else(|| d.task.clone())),
            message: Some(d.role.prompt(&d.task)),
            agent: d.agent,
            model: d.model,
            mode: d.mode,
            context: d.context,
        };
        let parent = self.row_id(caller).unwrap_or_default();
        let child = match self.new_thread_for(caller, &spec, true, Some(parent), cx) {
            Ok((_, row)) => row,
            Err(why) => {
                let _ = answer.send(BrowserReply::error(why));
                return;
            }
        };
        let id = self.tasks.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        self.tasks.push(crate::task::Task {
            id,
            parent,
            child,
            prompt: d.task,
            role: d.role,
            status: TaskStatus::Running,
            result: None,
            delivery: Delivery::Owed,
            created_at: crate::model::now_ms(),
            ended_at: None,
        });
        if d.wait {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(d.timeout_ms);
            self.add_wait(ThreadWait { project: caller.0, row: child, answer, deadline, task: Some(id) }, cx);
        } else {
            let reply = self.task_reply(id, false);
            let _ = answer.send(BrowserReply::text(reply.to_string()));
        }
        self.save_soon(cx);
        cx.notify();
    }

    /// A task of the calling thread's, by id.
    fn own_task(&mut self, caller: (usize, usize), id: i64) -> Result<usize, String> {
        let me = self.row_id(caller);
        self.tasks.iter().position(|t| t.id == id && Some(t.parent) == me).ok_or_else(|| format!("No task {id} from this thread."))
    }

    pub(super) fn task_status(&mut self, caller: (usize, usize), id: i64) -> Result<Value, String> {
        self.own_task(caller, id)?;
        Ok(self.task_reply(id, false))
    }

    pub(super) fn task_cancel(&mut self, caller: (usize, usize), id: i64) -> Result<Value, String> {
        let at = self.own_task(caller, id)?;
        self.reachable(caller, self.tasks[at].child)?;
        self.cancel_task(at);
        let mut reply = self.task_snapshot(at, false);
        reply["status"] = json!(self.tasks[at].status.as_str());
        Ok(reply)
    }

    /// Stop a task's child, its queued messages and its own hand-offs; drop
    /// the wake it owed, keeping any result already in.
    fn cancel_task(&mut self, at: usize) {
        let child = self.tasks[at].child;
        if let Some((p, i)) = self.thread_by_row_anywhere(child) {
            let t = &mut self.projects[p].threads[i];
            t.queued.clear();
            if t.state.busy() {
                t.send(crate::agent::Command::Cancel);
            }
        }
        let task = &mut self.tasks[at];
        if !task.status.ended() {
            task.status = TaskStatus::Cancelled;
            task.ended_at = Some(crate::model::now_ms());
        }
        if task.delivery == Delivery::Owed {
            task.delivery = Delivery::Dropped;
        }
        let below: Vec<usize> = (0..self.tasks.len()).filter(|&i| self.tasks[i].parent == child && !self.tasks[i].status.ended()).collect();
        for i in below {
            self.cancel_task(i);
        }
    }

    /// Send the thread saved as row `parent` the results its children owe it,
    /// as one message from Chat: at once when it's idle, steered in when its
    /// agent can be steered, else after its turn (`on_turn_end` calls again),
    /// so results that come in meanwhile arrive together.
    pub(super) fn deliver_owed(&mut self, parent: i64, cx: &mut Context<Self>) {
        let owed: Vec<usize> = (0..self.tasks.len())
            .filter(|&k| self.tasks[k].parent == parent && self.tasks[k].status.ended() && self.tasks[k].delivery == Delivery::Owed)
            .collect();
        let Some((p, i)) = self.thread_by_row_anywhere(parent).filter(|_| !owed.is_empty()) else { return };
        // A thread put away has its turns read back first, so the message goes after them.
        if self.projects[p].threads[i].unloaded {
            if let Some(store) = &self.store {
                store.load_blocks(&mut self.projects[p].threads[i]);
            }
            if self.projects[p].threads[i].unloaded {
                return;
            }
        }
        let t = &self.projects[p].threads[i];
        let busy = t.state.busy();
        if busy && !(t.ready && t.supports_steering) {
            return;
        }
        // A thread just stopped, or paused with its parent, isn't set going
        // by a result: it waits for the next message.
        let paused = self.tasks.iter().any(|k| k.child == parent && k.status == TaskStatus::Paused);
        if !busy && (paused || matches!(t.last_outcome, Some(TurnOutcome::Stopped))) {
            return;
        }
        let mut used = 0;
        let mut parts = Vec::new();
        for &k in &owed {
            let task = &self.tasks[k];
            let title = self.thread_by_row_anywhere(task.child).map_or_else(|| task.prompt.clone(), |(p, i)| self.projects[p].threads[i].title.to_string());
            let head = format!("Delegated task {} ({title}) in child thread {} [{}]", task.id, task.child, task.status.as_str());
            let inline = format!("{head}:\n{}", task.result.as_deref().unwrap_or("(no reply)"));
            let part = if used + inline.len() <= WAKE_INLINE_BYTES { inline } else { format!("{head}. Use task_status with taskId {} to read the result.", task.id) };
            used += part.len();
            parts.push(part);
        }
        for k in owed {
            self.tasks[k].delivery = Delivery::Delivered;
        }
        let message = parts.join("\n\n");
        self.deliver_with(p, i, Sender::Chat, message.clone(), message, busy, cx);
    }

    /// The thread saved as row `parent` was stopped: its hand-offs' turns
    /// stop and their queued messages go, and the tasks wait, still owing
    /// their results, until the parent hears from the person again.
    pub(super) fn pause_children(&mut self, parent: i64) {
        // Down through every child, going or not: one that ended its turn
        // may still have hand-offs of its own at work.
        let below: Vec<usize> = (0..self.tasks.len()).filter(|&k| self.tasks[k].parent == parent).collect();
        for k in below {
            let child = self.tasks[k].child;
            if !self.tasks[k].is_going() {
                self.pause_children(child);
                continue;
            }
            self.tasks[k].status = TaskStatus::Paused;
            if let Some((p, i)) = self.thread_by_row_anywhere(child) {
                let t = &mut self.projects[p].threads[i];
                t.queued.clear();
                if t.state.busy() {
                    t.send(crate::agent::Command::Cancel);
                }
            }
            self.pause_children(child);
        }
    }

    /// The person wrote to the thread saved as row `parent`: hand-offs its
    /// stop paused carry on, told so by the parent.
    pub(super) fn resume_children(&mut self, parent: i64, cx: &mut Context<Self>) {
        let paused: Vec<usize> = (0..self.tasks.len()).filter(|&k| self.tasks[k].parent == parent && self.tasks[k].status == TaskStatus::Paused).collect();
        let Some(title) = self.thread_by_row_anywhere(parent).map(|(p, i)| self.projects[p].threads[i].title.to_string()) else { return };
        for k in paused {
            let child = self.tasks[k].child;
            self.tasks[k].status = TaskStatus::Running;
            let Some((p, i)) = self.thread_by_row_anywhere(child) else { continue };
            let from = Sender::Thread { id: parent, title: title.clone() };
            let message = "Carry on with your task where you left off.".to_owned();
            self.deliver_with(p, i, from, message.clone(), message, false, cx);
            self.resume_children(child, cx);
        }
    }

    /// On opening: tasks whose child was cut off by quitting are stopped, with
    /// what the child had said, and every result still owed is sent.
    pub(super) fn recover_tasks(&mut self, cx: &mut Context<Self>) {
        for k in 0..self.tasks.len() {
            if !self.tasks[k].is_going() {
                continue;
            }
            let said = self.thread_by_row_anywhere(self.tasks[k].child).and_then(|(p, i)| {
                let t = &mut self.projects[p].threads[i];
                if let Some(store) = &self.store {
                    store.load_blocks(t);
                }
                t.blocks.iter().rev().find_map(|b| if let Block::Text(s) = b { Some(s.trim().to_owned()) } else { None })
            });
            let task = &mut self.tasks[k];
            task.status = TaskStatus::Stopped;
            task.result = task.result.take().or(said);
            task.ended_at = Some(crate::model::now_ms());
        }
        let mut parents: Vec<i64> = self.tasks.iter().filter(|t| t.delivery == Delivery::Owed).map(|t| t.parent).collect();
        parents.sort_unstable();
        parents.dedup();
        for parent in parents {
            self.deliver_owed(parent, cx);
        }
        // A wake left queued when Chat quit goes now; a queue the person
        // started waits for them.
        let woken: Vec<(usize, usize)> = (0..self.projects.len())
            .flat_map(|p| (0..self.projects[p].threads.len()).map(move |i| (p, i)))
            .filter(|&(p, i)| {
                let t = &self.projects[p].threads[i];
                !t.state.busy() && t.queued.front().is_some_and(|q| q.from == Sender::Chat)
            })
            .collect();
        for (p, i) in woken {
            if let Some(store) = &self.store {
                store.load_blocks(&mut self.projects[p].threads[i]);
            }
            if self.projects[p].threads[i].session.is_none() {
                self.connect(p, i, cx);
            }
            self.projects[p].threads[i].send_queued();
        }
        self.save_soon(cx);
    }

    /// A child's turn ended with no more queued: its task ends with what it said last.
    pub(super) fn end_task(&mut self, at: (usize, usize)) {
        let t = &self.projects[at.0].threads[at.1];
        let Some(row) = t.stored else { return };
        let Some(task) = self.tasks.iter_mut().find(|k| k.child == row && k.is_going()) else { return };
        let said = t.blocks.iter().rev().find_map(|b| if let Block::Text(s) = b { Some(s.trim().to_owned()) } else { None });
        let (status, why) = match &t.last_outcome {
            Some(TurnOutcome::Finished) => (TaskStatus::Completed, None),
            Some(TurnOutcome::Stopped) => (TaskStatus::Stopped, None),
            Some(TurnOutcome::Refused) => (TaskStatus::Failed, Some("The agent refused.".to_owned())),
            Some(TurnOutcome::OutOfTokens) => (TaskStatus::Failed, Some("The agent ran out of tokens.".to_owned())),
            Some(TurnOutcome::Paused) => (TaskStatus::Stopped, Some("Chat paused it at its cap on requests in one run. A message to it carries on from there.".to_owned())),
            Some(TurnOutcome::Failed(why)) => (TaskStatus::Failed, Some(why.clone())),
            None if t.state == ThreadState::Failed => (TaskStatus::Failed, t.problem.clone()),
            None => (TaskStatus::Stopped, None),
        };
        task.status = status;
        task.result = said.or(why);
        task.ended_at = Some(crate::model::now_ms());
    }

    /// A task as the tools show it, marking a finished result as delivered:
    /// the caller has it now. A timed-out wait still owes the wake.
    pub(super) fn task_reply(&mut self, id: i64, timed_out: bool) -> Value {
        let Some(at) = self.tasks.iter().position(|t| t.id == id) else { return json!({"taskId": id, "status": "missing"}) };
        let reply = self.task_snapshot(at, timed_out);
        let task = &mut self.tasks[at];
        if task.status.ended() && task.delivery == Delivery::Owed {
            task.delivery = Delivery::Delivered;
        }
        reply
    }

    /// T3's shape: task and child ids, status, the result once in, what the
    /// child is waiting on, and while it runs, what to do next.
    fn task_snapshot(&self, at: usize, timed_out: bool) -> Value {
        let task = &self.tasks[at];
        let child = self.thread_by_row_anywhere(task.child).map(|(p, i)| &self.projects[p].threads[i]);
        let question = child.is_some_and(|t| t.blocks.iter().any(|b| matches!(b, Block::Ask(a) if a.outcome.is_none())));
        let approval = child.and_then(|t| {
            t.blocks.iter().find_map(|b| match b {
                Block::Permission(p) if p.chosen.is_none() => Some(p.title.clone()),
                _ => None,
            })
        });
        let state = match task.status {
            TaskStatus::Running if child.is_some_and(|t| t.state == ThreadState::Waiting) => TaskStatus::Waiting,
            other => other,
        };
        let mut reply = json!({
            "taskId": task.id,
            "childThreadId": task.child,
            "status": state.as_str(),
            "childStatus": child.map(|t| status(t.state)),
            "summary": task.result,
            "hasPendingQuestion": question,
            "pendingApproval": approval,
            "waitTimedOut": timed_out,
        });
        if !task.status.ended() {
            reply["next"] = json!(NEXT);
        }
        reply
    }

    /// How many of a thread's hand-offs are still going.
    pub(super) fn children_running(&self, t: &Thread) -> Option<usize> {
        let row = t.stored?;
        Some(self.tasks.iter().filter(|k| k.parent == row && k.is_going()).count())
    }

    /// Where the thread saved as row `row` is, in any project.
    pub(super) fn thread_by_row_anywhere(&self, row: i64) -> Option<(usize, usize)> {
        (0..self.projects.len()).find_map(|p| self.thread_by_row(p, row).map(|i| (p, i)))
    }
}
