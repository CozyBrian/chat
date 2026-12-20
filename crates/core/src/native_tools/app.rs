//! Chat's own tools for working with the other threads of a project (list,
//! search, read, message, start, hand off, stop), for naming the thread,
//! for the browser tab and prototyping canvas beside the chat, and for
//! saying which Git worktree the thread works in, as Claude Code and Codex
//! reach them through Chat's MCP server. Here the
//! call goes straight to the running app over the same socket
//! (`worktree_tool`), and the app answers it: which threads a thread may see
//! or touch, and in what mode a thread it starts may run, is decided there,
//! for every agent alike, never by the model or by this side.
use super::{Access, Action, Cancel, Checked, Output, Stage, Status, Workspace, permission::Request};
use crate::{
    agent::Kind,
    worktree_tool::{BrowserReply, Message},
};
use serde_json::{Value, json};

const TITLE: &str = "set_title";
const WORKTREE: &str = "set_worktree";
/// How large a picture is sent to the model, on its longer side.
const PICTURE_SIDE: u32 = 1280;

/// Whether the app is there to answer.
pub fn available() -> bool {
    crate::worktree_tool::socket().is_some_and(|path| path.exists())
}

/// The tools, as a request offers them. Not strict: their arguments are
/// checked by the app's own parser, as for every agent.
pub fn definitions() -> Vec<Value> {
    let mut tools: Vec<Value> = crate::thread_tool::describe()
        .into_iter()
        .map(|tool| json!({ "type": "function", "name": tool["name"], "description": tool["description"], "strict": false, "parameters": tool["inputSchema"] }))
        .collect();
    tools.push(json!({
        "type": "function",
        "name": TITLE,
        "description": "Name this thread: a few words saying what it is about, shown in the thread list.",
        "strict": false,
        "parameters": { "type": "object", "properties": { "title": { "type": "string" } }, "required": ["title"] },
    }));
    let worktree = crate::worktree_tool::describe_worktree();
    let more = crate::worktree_tool::describe_browser().into_iter().chain(std::iter::once(worktree));
    tools.extend(more.map(|tool| json!({ "type": "function", "name": tool["name"], "description": tool["description"], "strict": false, "parameters": tool["inputSchema"] })));
    tools
}

fn browser(name: &str) -> bool {
    name.starts_with("browser_") || name.starts_with("canvas_")
}

/// Whether `name` is one of these tools.
pub fn is_app_tool(name: &str) -> bool {
    name == TITLE || name == WORKTREE || browser(name) && crate::worktree_tool::browser_call(name, &json!({})).is_some() || crate::thread_tool::describe().iter().any(|tool| tool["name"] == name)
}

/// The permission action an app tool is checked as.
pub fn action(name: &str) -> &'static str {
    if browser(name) {
        "browser"
    } else if name == WORKTREE {
        "worktree"
    } else {
        "thread"
    }
}

/// What a thread tool needs nobody's say for: it only looks.
fn reads(name: &str) -> bool {
    matches!(name, "thread_list" | "thread_search" | "thread_read" | "thread_wait" | "task_status")
}

pub(super) fn check(workspace: &Workspace, name: &str, arguments: Value) -> Result<Checked, Output> {
    let Some(thread) = workspace.thread_id else {
        return Err(Output::error(format!("`{name}` needs a thread in the app, and this session has none.")));
    };
    let mut resource = name.to_string();
    let message = if name == TITLE {
        let title = arguments["title"].as_str().map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| Output::error("Give the thread a title."))?;
        Message::Title { thread, title: title.chars().take(120).collect() }
    } else if name == WORKTREE {
        // The project's own folders, not Plan's or a worktree already added.
        let folders: Vec<std::path::PathBuf> = workspace
            .roots
            .iter()
            .filter(|root| Some(&root.path) != workspace.plans.as_ref() && !workspace.worktrees.iter().any(|(_, tree)| *tree == root.path))
            .map(|root| root.path.clone())
            .collect();
        let tree = arguments["worktree"].as_str().ok_or_else(|| Output::error("`worktree` is required."))?;
        let mut report = crate::worktree_tool::resolve(&folders, arguments["folder"].as_str(), tree).map_err(Output::error)?;
        report.thread = thread;
        resource = report.worktree.as_ref().unwrap_or(&report.folder).to_string_lossy().into_owned();
        Message::Worktree(report)
    } else if browser(name) {
        match crate::worktree_tool::browser_call(name, &arguments) {
            Some(Ok(call)) => {
                if let crate::worktree_tool::BrowserCall::Open { url, .. } = &call {
                    resource = url.clone();
                }
                Message::Browser { thread, call }
            }
            Some(Err(why)) => return Err(Output::error(why)),
            None => return Err(Output::error(format!("There is no tool named `{name}`."))),
        }
    } else {
        match crate::thread_tool::parse(name, &arguments) {
            Some(Ok(call)) => Message::Threads { thread, call },
            Some(Err(why)) => return Err(Output::error(why)),
            None => return Err(Output::error(format!("There is no tool named `{name}`."))),
        }
    };
    let title = match &message {
        Message::Title { title, .. } => format!("Name thread · {title}"),
        Message::Worktree(report) => match &report.worktree {
            Some(tree) => format!("Work in {}", tree.display()),
            None => format!("Work in {}", report.folder.display()),
        },
        _ => name.replace('_', " "),
    };
    let kind = if reads(name) { Kind::Search } else if browser(name) { Kind::Fetch } else { Kind::Other };
    let requests = vec![Request::new(action(name), vec![resource])];
    Ok(Checked::new(title, kind, Access::Read, Vec::new(), requests, Stage::Ready { diffs: Vec::new(), action: Action::App(message) }))
}

/// Put the call to the app and pass on its answer.
pub(super) async fn run(message: Message, cancel: &Cancel) -> Output {
    let Some(socket) = crate::worktree_tool::socket().map(std::path::Path::to_path_buf) else {
        return Output::error("Chat isn't listening for thread tools right now.");
    };
    let title = matches!(message, Message::Title { .. } | Message::Worktree(_));
    let worktree = match &message {
        Message::Worktree(report) => Some(report.clone()),
        _ => None,
    };
    let asked = tokio::task::spawn_blocking(move || crate::worktree_tool::exchange(&socket, &message));
    let reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Output::failed(Status::Cancelled, "Stopped by the user before the app answered."),
        reply = asked => reply.unwrap_or_else(|_| Err("The call stopped unexpectedly.".into())),
    };
    let reply = match reply {
        Ok(reply) => reply,
        Err(why) => return Output::error(format!("The app couldn't be reached: {why}")),
    };
    if title {
        return match (reply.trim(), worktree) {
            ("ok", Some(report)) => Output::ok(json!({
                "message": match &report.worktree {
                    Some(tree) => format!("This thread now works in {}. It is a project root of its own: pass its id as `root` to work there.", tree.display()),
                    None => format!("This thread is back to working in {}.", report.folder.display()),
                },
            })),
            ("ok", None) => Output::ok(json!({ "message": "The thread is named." })),
            (other, _) => Output::error(other.to_string()),
        };
    }
    let answer: BrowserReply = match serde_json::from_str(&reply) {
        Ok(answer) => answer,
        Err(_) => return Output::error(format!("The app answered oddly: {}", super::clip(reply.trim(), 200))),
    };
    let shown = super::clip(&answer.text, 4000).to_string();
    // A picture the app took goes to the model as one, made small enough to send.
    if !answer.error
        && let Some(picture) = answer.image.as_deref().and_then(picture)
    {
        let mut output = Output::ok(json!({ "text": answer.text })).shown(shown);
        output.images.push(picture);
        return output;
    }
    match answer.error {
        true => Output::error(answer.text).shown(shown),
        false => {
            // The app answers in JSON where it has structure; it goes to the model as it came.
            let body = serde_json::from_str::<Value>(&answer.text).ok().filter(Value::is_object).unwrap_or_else(|| json!({ "text": answer.text }));
            Output::ok(body).shown(shown)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cancel, Mode, check as check_call, testing::*};
    use super::*;
    use crate::thread_tool::ThreadCall;

    #[tokio::test]
    async fn thread_tools_go_to_the_app_and_the_app_decides() {
        // The app's side, as Chat serves it to every agent: here, a stand-in that answers and remembers.
        let heard: std::sync::Arc<std::sync::Mutex<Vec<Message>>> = Default::default();
        let kept = heard.clone();
        crate::worktree_tool::listen(move |message, answer| {
            kept.lock().unwrap().push(message.clone());
            if let Some(answer) = answer {
                let reply = match message {
                    Message::Threads { call: ThreadCall::List { .. }, .. } => BrowserReply::text(json!({"threads": [{"id": 7, "title": "Docs"}]}).to_string()),
                    Message::Threads { call: ThreadCall::Send { .. }, .. } => BrowserReply::error("mode_escalation_denied: that thread may do more than yours."),
                    Message::Browser { call: crate::worktree_tool::BrowserCall::Screenshot { .. }, .. } => BrowserReply { text: "The tab shows the app.".into(), image: Some(png(2000, 1000)), error: false },
                    _ => BrowserReply::text("done"),
                };
                let _ = answer.send(reply);
            }
        })
        .unwrap();
        assert!(available());
        let project = Project::new("app-tools");
        let workspace = Workspace { thread_id: Some(42), ..project.workspace() };
        // Offered under their own names, each with the app's own description.
        let names: Vec<String> = definitions().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
        assert!(names.contains(&"thread_list".into()) && names.contains(&"delegate_task".into()) && names.contains(&"set_title".into()));
        let listed = call(&workspace, Mode::Plan, "thread_list", json!({"limit": 5})).await;
        assert_eq!(body(&listed)["threads"][0]["id"], 7);
        // A refusal is the app's, said as it said it.
        let refused = call(&workspace, Mode::Plan, "thread_send", json!({"threadId": 7, "message": "do it"})).await;
        assert!(refused.status == Status::Error && refused.model.contains("mode_escalation_denied"), "{}", refused.model);
        assert_eq!(call(&workspace, Mode::Build, "set_title", json!({"title": "  Fix the parser  "})).await.status, Status::Ok);
        let heard_again = heard.clone();
        let heard = heard.lock().unwrap().clone();
        assert!(matches!(&heard[0], Message::Threads { thread: 42, call: ThreadCall::List { limit: 5, .. } }), "{heard:?}");
        assert!(matches!(&heard[2], Message::Title { thread: 42, title } if title == "Fix the parser"));
        // Arguments the app's parser refuses never reach it; nor does a session with no thread in the app.
        let bad = check_call(&workspace, Mode::Build, "thread_search", &json!({"query": "x"}).to_string()).await;
        assert!(bad.is_err_and(|e| e.model.contains("at least 2")));
        let loose = check_call(&project.workspace(), Mode::Build, "thread_list", "{}").await;
        assert!(loose.is_err_and(|e| e.model.contains("needs a thread in the app")));

        // The browser tab: a page opened is checked by its URL; a screenshot comes back as a picture, made small enough to send.
        let opened = check_call(&workspace, Mode::Build, "browser_open", &json!({"url": "localhost:5173"}).to_string()).await.unwrap();
        assert_eq!((opened.requests[0].action.as_str(), opened.requests[0].resources.clone()), ("browser", vec!["localhost:5173".to_string()]));
        let shot = call(&workspace, Mode::Plan, "browser_screenshot", json!({})).await;
        assert_eq!((shot.status, body(&shot)["text"].as_str()), (Status::Ok, Some("The tab shows the app.")));
        let picture = shot.images.first().expect("a picture");
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD.decode(picture.strip_prefix("data:image/png;base64,").unwrap()).unwrap();
        let shrunk = image::load_from_memory(&bytes).unwrap();
        assert_eq!((shrunk.width(), shrunk.height()), (1280, 640));

        // A worktree of the project's repository: the app is told, and the workspace gains it as a root.
        let git = |dir: &std::path::Path, args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success(), "{args:?}");
        git(&project.0, &["init", "-q", "-b", "main"]);
        git(&project.0, &["-c", "user.email=t@e", "-c", "user.name=T", "commit", "-q", "--allow-empty", "-m", "first"]);
        let tree = project.0.with_extension("tree");
        git(&project.0, &["worktree", "add", "-q", &tree.to_string_lossy(), "-b", "side"]);
        let tree = std::fs::canonicalize(&tree).unwrap();
        let prepared = ready(&workspace, Mode::Build, "set_worktree", json!({"worktree": tree.to_string_lossy()})).await;
        let switched = Workspace::switched(&prepared).expect("a switch");
        assert_eq!(switched, (project.0.clone(), Some(tree.clone())));
        assert_eq!(prepared.run(&workspace, &Cancel::default(), &|_| {}).await.status, Status::Ok);
        assert!(heard_last(&heard_again).is_some_and(|m| matches!(m, Message::Worktree(report) if report.thread == 42 && report.worktree.as_ref() == Some(&tree))));
        let moved = workspace.clone().with_worktree(&switched.0, switched.1.as_deref());
        let worktree_root = moved.roots.iter().find(|r| r.path == tree).expect("the worktree is a root");
        assert!(worktree_root.id.ends_with("-worktree"));
        assert_eq!(moved.with_worktree(&project.0, None).roots.len(), workspace.roots.len(), "and back again");
        let outside = check_call(&workspace, Mode::Build, "set_worktree", &json!({"worktree": "/tmp"}).to_string()).await;
        assert!(outside.is_err());
        let _ = std::fs::remove_dir_all(&tree);
    }

    fn heard_last(heard: &std::sync::Arc<std::sync::Mutex<Vec<Message>>>) -> Option<Message> {
        heard.lock().unwrap().last().cloned()
    }

    /// A PNG of `width` by `height`, as base64.
    fn png(width: u32, height: u32) -> String {
        use base64::Engine as _;
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(width, height).write_to(&mut out, image::ImageFormat::Png).unwrap();
        base64::engine::general_purpose::STANDARD.encode(out.into_inner())
    }
}

/// A PNG, as base64, no larger than [`PICTURE_SIDE`] on its longer side, as a data URL.
fn picture(png: &str) -> Option<String> {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    let bytes = engine.decode(png.trim()).ok()?;
    let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()?;
    let small = if decoded.width().max(decoded.height()) > PICTURE_SIDE { decoded.thumbnail(PICTURE_SIDE, PICTURE_SIDE) } else { decoded };
    let mut out = std::io::Cursor::new(Vec::new());
    small.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(format!("data:image/png;base64,{}", engine.encode(out.into_inner())))
}
