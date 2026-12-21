//! Tools that let an agent work with the other threads in its project, ported
//! from T3 Code's: start new threads (`thread_launch`, `create_threads`), find
//! and read threads (`thread_list`, `thread_search`, `thread_read`), message one
//! and wait for its reply (`thread_send`, `thread_wait`), stop one
//! (`thread_interrupt`), and hand a task to a child thread that wakes the caller
//! when it's done (`delegate_task`, `task_status`, `task_cancel`).
//!
//! This file only describes the tools and checks their arguments; the calls go
//! to the running app over the same socket as the other tools
//! (`worktree_tool::Message::Threads`), and the app answers them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The longest a call may wait on another thread, so the agent's own tool
/// call never runs into its client's timeout. T3 Code uses the same ceiling.
pub const WAIT_MAX_MS: u64 = 45_000;
pub const WAIT_DEFAULT_MS: u64 = 30_000;
/// The most a `thread_read` answer may hold, in bytes (about Claude Code's
/// tool result limit).
pub const READ_MAX_BYTES: usize = 30_000;
/// What a running hand-off's caller is told to do next.
pub const NEXT: &str = "Completion wakes this thread. Do not wait on it or poll it. Continue other work, and end your turn when none is left.";

/// When to use these tools, given to every agent (in the MCP `initialize`
/// reply, and in Claude's session prompt). Adapted from T3 Code's.
pub const INSTRUCTIONS: &str = "Chat's thread tools:\n\
- `thread_launch` and `create_threads` make new top-level threads, only when the user asks for a new thread. \"Subagent\", \"delegate\" and \"parallel\" never mean one.\n\
- Use `delegate_task` for background work, another agent, or settings the user asked for.\n\
- Follow a running hand-off's `next`. Don't poll it with `task_status`, sleep or watchers. Stop one you no longer need with `task_cancel`, never `thread_interrupt` on its child.\n\
- Every new review or re-check is a new `delegate_task`, never a `thread_send` to an old child.\n\
- As a child, do the work yourself; start no hand-offs unless your task says to. Report side findings instead of launching threads.\n\
- To name a thread in anything you write, link it as `[its title](chat://thread/<id>)`. Chat shows the link as the thread's name and opens the thread on click; a bare thread number means nothing to the user.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadView {
    #[default]
    Messages,
    Activity,
    /// The handoff digest of the thread (`model::digest`).
    Brief,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    /// Start a turn if idle; steer if running and the agent can; else queue.
    #[default]
    Auto,
    Queue,
    Steer,
}

/// What a new thread is told of the thread that started it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Context {
    /// Only its task, as in T3 Code.
    #[default]
    None,
    /// The caller's handoff digest, then the task.
    Brief,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Implementation,
    Research,
    Review,
    Design,
    Test,
    #[default]
    General,
}
impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Implementation => "implementation",
            Role::Research => "research",
            Role::Review => "review",
            Role::Design => "design",
            Role::Test => "test",
            Role::General => "general",
        }
    }
    /// The task as the child receives it, with the role asked for.
    pub fn prompt(self, task: &str) -> String {
        match self {
            Role::General => task.to_owned(),
            role => format!("Act as the {} sub-agent for this task.\n\n{task}", role.name()),
        }
    }
}

/// A thread to start: its title, first message, and who runs it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewThread {
    pub title: Option<String>,
    pub message: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub context: Context,
}

/// A task handed to a child thread.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegate {
    pub task: String,
    pub title: Option<String>,
    pub role: Role,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub context: Context,
    /// Wait up to `timeout_ms` for the child before falling back to a wake.
    pub wait: bool,
    pub timeout_ms: u64,
}

/// A thread tool call, as it crosses the socket to the app. Thread and task
/// ids are saved row ids, which stay the same across restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum ThreadCall {
    List { title_contains: Option<String>, statuses: Vec<String>, include_children: bool, limit: usize, cursor: Option<String> },
    Search { query: String, limit: usize },
    Read { thread: i64, view: ReadView, before: Option<i64>, after: Option<i64>, limit: usize, max_chars_per_item: usize, item: Option<i64>, text_offset: Option<usize> },
    Send { thread: i64, message: String, mode: SendMode },
    Wait { thread: i64, timeout_ms: u64 },
    Interrupt { thread: i64, stop: bool },
    Launch(NewThread),
    Create { threads: Vec<NewThread> },
    Delegate(Delegate),
    TaskStatus { task: i64 },
    TaskCancel { task: i64, reason: Option<String> },
}

fn text(args: &Value, key: &str) -> Option<String> {
    args[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}
fn required(args: &Value, key: &str) -> Result<String, String> {
    text(args, key).ok_or_else(|| format!("`{key}` is required."))
}
fn id(args: &Value, key: &str) -> Result<i64, String> {
    args[key].as_i64().ok_or_else(|| format!("`{key}` is required."))
}
fn count(args: &Value, key: &str, default: usize, max: usize) -> usize {
    args[key].as_u64().map_or(default, |n| (n as usize).clamp(1, max))
}
fn wait_ms(args: &Value) -> u64 {
    args["timeoutMs"].as_u64().map_or(WAIT_DEFAULT_MS, |n| n.clamp(1, WAIT_MAX_MS))
}
/// One of a fixed set of words, by its serde name.
fn choice<T: for<'de> Deserialize<'de> + Default>(args: &Value, key: &str, allowed: &str) -> Result<T, String> {
    match &args[key] {
        Value::Null => Ok(T::default()),
        v => serde_json::from_value(v.clone()).map_err(|_| format!("`{key}` must be one of {allowed}.")),
    }
}
fn new_thread(args: &Value) -> Result<NewThread, String> {
    Ok(NewThread {
        title: text(args, "title"),
        message: text(args, "message").or_else(|| text(args, "prompt")),
        agent: text(args, "agent"),
        model: text(args, "model"),
        mode: text(args, "mode"),
        context: choice(args, "context", "none, brief")?,
    })
}

/// The thread tool `name` called with `args`, checked; `None` if `name` isn't one of these tools.
pub fn parse(name: &str, args: &Value) -> Option<Result<ThreadCall, String>> {
    let call = match name {
        "thread_list" => Ok(ThreadCall::List {
            title_contains: text(args, "titleContains"),
            statuses: args["statuses"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).take(10).collect()).unwrap_or_default(),
            include_children: args["includeChildren"].as_bool().unwrap_or(false),
            limit: count(args, "limit", 10, 100),
            cursor: text(args, "cursor"),
        }),
        "thread_search" => (|| {
            let query = required(args, "query")?;
            if query.chars().count() < 2 {
                return Err("`query` needs at least 2 characters.".to_owned());
            }
            Ok(ThreadCall::Search { query, limit: count(args, "limit", 10, 50) })
        })(),
        "thread_read" => (|| {
            Ok(ThreadCall::Read {
                thread: id(args, "threadId")?,
                view: choice(args, "view", "messages, activity, brief")?,
                before: args["beforePosition"].as_i64(),
                after: args["afterPosition"].as_i64(),
                limit: count(args, "limit", 10, 100),
                max_chars_per_item: count(args, "maxCharsPerItem", 500, 20_000),
                item: args["itemId"].as_i64(),
                text_offset: args["textOffset"].as_u64().map(|n| n as usize),
            })
        })(),
        "thread_send" => (|| {
            let thread = id(args, "threadId")?;
            let message = required(args, "message")?;
            Ok(ThreadCall::Send { thread, message, mode: choice(args, "mode", "auto, queue, steer")? })
        })(),
        "thread_wait" => id(args, "threadId").map(|thread| ThreadCall::Wait { thread, timeout_ms: wait_ms(args) }),
        "thread_interrupt" => id(args, "threadId").map(|thread| ThreadCall::Interrupt { thread, stop: args["stop"].as_bool().unwrap_or(false) }),
        "thread_launch" => new_thread(args).map(ThreadCall::Launch),
        "create_threads" => (|| {
            let list = args["threads"].as_array().cloned().unwrap_or_default();
            if list.is_empty() || list.len() > 20 {
                return Err("`threads` takes 1 to 20 threads.".to_owned());
            }
            Ok(ThreadCall::Create { threads: list.iter().map(new_thread).collect::<Result<_, _>>()? })
        })(),
        "delegate_task" => (|| {
            Ok(ThreadCall::Delegate(Delegate {
                task: required(args, "task")?,
                title: text(args, "title"),
                role: choice(args, "role", "implementation, research, review, design, test, general")?,
                agent: text(args, "agent"),
                model: text(args, "model"),
                mode: text(args, "mode"),
                context: choice(args, "context", "none, brief")?,
                wait: args["wait"].as_bool().unwrap_or(false),
                timeout_ms: wait_ms(args),
            }))
        })(),
        "task_status" => id(args, "taskId").map(|task| ThreadCall::TaskStatus { task }),
        "task_cancel" => id(args, "taskId").map(|task| ThreadCall::TaskCancel { task, reason: text(args, "reason") }),
        _ => return None,
    };
    Some(call)
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"name": name, "description": description, "inputSchema": {"type": "object", "properties": properties, "required": required}})
}

/// The thread tools, as `tools/list` gives them.
pub fn describe() -> Vec<Value> {
    let thread_id = json!({"type": "integer", "description": "The thread's id, from thread_list or a tool's reply."});
    let new_thread_props = json!({
        "title": {"type": "string"},
        "message": {"type": "string", "description": "Its first message."},
        "agent": {"type": "string", "description": "Another configured agent's name. Defaults to yours."},
        "model": {"type": "string"},
        "mode": {"type": "string", "description": "A permission mode no broader than yours. Defaults to yours."},
        "context": {"type": "string", "enum": ["none", "brief"], "description": "\"brief\" puts a digest of this thread before the message."}
    });
    vec![
        tool("thread_list", "List the threads in this project: id, title, status (running, needs the person, finished, idle, failed), agent, mode and parent. Child threads are left out unless includeChildren.", json!({
            "titleContains": {"type": "string"}, "statuses": {"type": "array", "items": {"type": "string"}},
            "includeChildren": {"type": "boolean"}, "limit": {"type": "integer", "description": "Default 10, at most 100."}, "cursor": {"type": "string"}
        }), &[]),
        tool("thread_search", "Search this project's threads by title and message text. Returns matches with a snippet.", json!({
            "query": {"type": "string", "description": "At least 2 characters."}, "limit": {"type": "integer", "description": "At most 50."}
        }), &["query"]),
        tool("thread_read", "Read a thread, newest first, a page at a time. view \"brief\" returns a digest of the whole conversation instead: the quickest way to catch up.", json!({
            "threadId": thread_id, "view": {"type": "string", "enum": ["messages", "activity", "brief"]},
            "beforePosition": {"type": "integer"}, "afterPosition": {"type": "integer"},
            "limit": {"type": "integer"}, "maxCharsPerItem": {"type": "integer"}, "itemId": {"type": "integer"}, "textOffset": {"type": "integer"}
        }), &["threadId"]),
        tool("thread_send", "Send a message to another thread, marked as from you. Its reply doesn't come back by itself: follow with thread_wait, then thread_read.", json!({
            "threadId": thread_id, "message": {"type": "string"},
            "mode": {"type": "string", "enum": ["auto", "queue", "steer"], "description": "auto starts a turn, or steers a running one when the agent can, else queues."}
        }), &["threadId", "message"]),
        tool("thread_wait", "Wait for a thread's running turn to end, up to timeoutMs (default 30000, at most 45000). On a timeout with `next`, end your turn; without, call again.", json!({
            "threadId": thread_id, "timeoutMs": {"type": "integer"}
        }), &["threadId"]),
        tool("thread_interrupt", "Stop a thread's running turn. stop: true also holds its queued messages and stops its children, like the Stop button.", json!({
            "threadId": thread_id, "stop": {"type": "boolean"}
        }), &["threadId"]),
        tool("thread_launch", "Start a new thread in the sidebar, only when the user asks for one. Follow it with thread_wait or thread_read.", new_thread_props.clone(), &["message"]),
        tool("create_threads", "Start several new threads at once (1 to 20), only when the user asks for them.", json!({
            "threads": {"type": "array", "items": {"type": "object", "properties": new_thread_props, "required": ["message"]}}
        }), &["threads"]),
        tool("delegate_task", "Hand a task to a child agent in its own thread. It gets only `task`, no history unless context is \"brief\". No secrets in `task`. Its result wakes this thread: follow `next`.", json!({
            "task": {"type": "string"}, "title": {"type": "string"},
            "role": {"type": "string", "enum": ["implementation", "research", "review", "design", "test", "general"]},
            "agent": {"type": "string"}, "model": {"type": "string"}, "mode": {"type": "string"},
            "context": {"type": "string", "enum": ["none", "brief"]},
            "wait": {"type": "boolean", "description": "Wait up to timeoutMs for the result; on a timeout it wakes this thread instead."},
            "timeoutMs": {"type": "integer"}
        }), &["task"]),
        tool("task_status", "A hand-off's status, and its result once it's done. Don't call it on a running task before its wake arrives.", json!({
            "taskId": {"type": "integer"}
        }), &["taskId"]),
        tool("task_cancel", "Stop a hand-off: its child, the child's own hand-offs and queued messages. A result already in is kept.", json!({
            "taskId": {"type": "integer"}, "reason": {"type": "string"}
        }), &["taskId"]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_thread_tool_is_listed() {
        let names: Vec<String> = describe().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(
            names,
            [
                "thread_list", "thread_search", "thread_read", "thread_send", "thread_wait", "thread_interrupt",
                "thread_launch", "create_threads", "delegate_task", "task_status", "task_cancel"
            ]
        );
        for tool in describe() {
            assert!(tool["inputSchema"]["type"] == "object", "{tool}");
            assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
    }

    #[test]
    fn limits_are_clamped_and_defaults_filled() {
        let call = |name: &str, args: serde_json::Value| parse(name, &args).unwrap().unwrap();
        assert_eq!(call("thread_wait", json!({"threadId": 3, "timeoutMs": 90000})), ThreadCall::Wait { thread: 3, timeout_ms: 45_000 });
        assert_eq!(call("thread_wait", json!({"threadId": 3})), ThreadCall::Wait { thread: 3, timeout_ms: 30_000 });
        let ThreadCall::Read { limit, max_chars_per_item, view, .. } = call("thread_read", json!({"threadId": 3, "limit": 500, "maxCharsPerItem": 50000})) else {
            panic!("not a read")
        };
        assert_eq!((limit, max_chars_per_item, view), (100, 20_000, ReadView::Messages));
        let ThreadCall::List { limit, include_children, .. } = call("thread_list", json!({})) else { panic!("not a list") };
        assert_eq!((limit, include_children), (10, false));
        assert_eq!(call("thread_send", json!({"threadId": 4, "message": "hi"})), ThreadCall::Send { thread: 4, message: "hi".into(), mode: SendMode::Auto });
        let ThreadCall::Delegate(d) = call("delegate_task", json!({"task": "review it", "role": "review"})) else { panic!("not a delegation") };
        assert_eq!((d.role, d.wait, d.timeout_ms, d.context), (Role::Review, false, 30_000, Context::None));
        let ThreadCall::Launch(n) = call("thread_launch", json!({"title": "Docs", "context": "brief"})) else { panic!("not a launch") };
        assert_eq!((n.title.as_deref(), n.context), (Some("Docs"), Context::Brief));
    }

    #[test]
    fn bad_arguments_say_what_to_fix() {
        let err = |name: &str, args: serde_json::Value| parse(name, &args).unwrap().unwrap_err();
        assert!(err("thread_search", json!({"query": "a"})).contains("2 characters"));
        assert!(err("create_threads", json!({"threads": []})).contains("1 to 20"));
        let many: Vec<_> = (0..21).map(|_| json!({"prompt": "x"})).collect();
        assert!(err("create_threads", json!({"threads": many})).contains("1 to 20"));
        assert_eq!(err("thread_send", json!({"threadId": 4})), "`message` is required.");
        assert_eq!(err("thread_send", json!({"message": "hi"})), "`threadId` is required.");
        assert!(err("delegate_task", json!({"task": "x", "role": "boss"})).contains("role"));
        assert!(err("delegate_task", json!({"task": "  "})).contains("`task`"));
        assert!(err("thread_send", json!({"threadId": 4, "message": "hi", "mode": "shout"})).contains("mode"));
        assert!(parse("not_a_thread_tool", &json!({})).is_none());
    }

    #[test]
    fn calls_cross_the_socket_intact() {
        let call = parse("delegate_task", &json!({"task": "review", "title": "Review", "agent": "Codex", "wait": true, "timeoutMs": 1000})).unwrap().unwrap();
        let wire = serde_json::to_string(&call).unwrap();
        assert!(wire.contains(r#""call":"delegate""#), "{wire}");
        assert_eq!(serde_json::from_str::<ThreadCall>(&wire).unwrap(), call);
    }
}
