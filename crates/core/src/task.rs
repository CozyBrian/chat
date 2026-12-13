//! A task an agent handed to a child thread (`delegate_task`): what it was
//! asked, how it's going, what it came back with, and whether that result is
//! still owed to the thread that asked. Saved in the `tasks` table.

use crate::thread_tool::Role;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    /// The child needs the person: a permission or a question.
    Waiting,
    Completed,
    Failed,
    Cancelled,
    /// Cut off: stopped by the person, or by quitting.
    Stopped,
    /// Held when its parent was stopped; the parent's next message from the
    /// person sets it going again.
    Paused,
}
impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Running => "running",
            TaskStatus::Waiting => "waiting",
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Stopped => "stopped",
            TaskStatus::Paused => "paused",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Running, Self::Waiting, Self::Completed, Self::Failed, Self::Cancelled, Self::Stopped, Self::Paused].into_iter().find(|t| t.as_str() == s)
    }
    pub fn ended(self) -> bool {
        !matches!(self, TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Paused)
    }
}

/// Whether a task's result still has to reach the thread that asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Owed,
    /// Sent to the parent, or read by it with `task_status`.
    Delivered,
    /// Cancelled before it was due.
    Dropped,
}
impl Delivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Delivery::Owed => "owed",
            Delivery::Delivered => "delivered",
            Delivery::Dropped => "dropped",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Owed, Self::Delivered, Self::Dropped].into_iter().find(|d| d.as_str() == s)
    }
}

/// Threads are named by their saved row ids.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: i64,
    pub parent: i64,
    pub child: i64,
    pub prompt: String,
    pub role: Role,
    pub status: TaskStatus,
    pub result: Option<String>,
    pub delivery: Delivery,
    pub created_at: i64,
    pub ended_at: Option<i64>,
}

impl Task {
    /// Running or waiting on the person: neither ended nor paused.
    pub fn is_going(&self) -> bool {
        matches!(self.status, TaskStatus::Running | TaskStatus::Waiting)
    }
}

pub fn role_from(s: &str) -> Role {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).unwrap_or_default()
}
