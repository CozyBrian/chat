//! Tools the agent can call to tell the app about its thread: which Git
//! worktree it is working in for a project folder (`set_worktree`), and what
//! the thread is called (`set_title`); and tools to use the browser tab beside
//! the chat (`browser_*`). The agent starts this binary again as a stdio MCP
//! server (`chat --worktree-tool …`); a call is checked and passed to the
//! running app over a local socket (see [`crate::local_socket`]). Reports are answered at once; browser calls
//! wait for the app to answer.
use serde_json::{Value, json};
use crate::local_socket::{self, Stream};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

/// The flag that starts the binary as the tool server instead of the app.
pub const FLAG: &str = "--worktree-tool";
const TOOL: &str = "set_worktree";
const TITLE_TOOL: &str = "set_title";
/// Longer titles are cut here; the thread list shows far less anyway.
const TITLE_LIMIT: usize = 120;

/// A report from a thread's agent: `folder` is the project folder, `worktree`
/// the checkout it now works in, or `None` for the folder itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub thread: usize,
    pub folder: PathBuf,
    pub worktree: Option<PathBuf>,
}

/// What an agent's tool call tells the app.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Message {
    Worktree(Report),
    Title { thread: usize, title: String },
    /// Something to do in the thread's browser tab, answered with a [`BrowserReply`].
    Browser { thread: usize, call: BrowserCall },
    /// A thread tool call (see `thread_tool`), answered the same way.
    Threads { thread: usize, call: crate::thread_tool::ThreadCall },
}

/// What an agent asks of its browser tab.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum BrowserCall {
    /// Load a URL, a `localhost` port or a path in the project; in a new tab if asked.
    Open { url: String, #[serde(default)] new_tab: bool },
    Reload,
    /// A picture of what shows, or of one element.
    Screenshot { selector: Option<String> },
    Console { #[serde(default)] errors_only: bool, #[serde(default)] clear: bool },
    /// The body of an async function, run in the page.
    Eval { script: String },
    /// A new prototyping canvas in the project, opened in the browser tab.
    CanvasCreate { name: String, platform: String },
    /// A canvas, by name or path, opened in the browser tab.
    CanvasOpen { canvas: String },
    /// The board, or one screen at its frame's size.
    CanvasScreenshot { canvas: Option<String>, artboard: Option<String> },
}

/// The app's answer to a browser call: text, and a PNG (base64) when there's a picture.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BrowserReply {
    pub text: String,
    pub image: Option<String>,
    pub error: bool,
}
impl BrowserReply {
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }
    pub fn error(text: impl Into<String>) -> Self {
        Self { text: text.into(), error: true, image: None }
    }
}

/// Where the app answers a browser call.
pub type Answer = std::sync::mpsc::Sender<BrowserReply>;
/// How long a browser call may take before the agent is told it didn't finish.
const BROWSER_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

static SOCKET: OnceLock<PathBuf> = OnceLock::new();

/// Where the app listens, once it does.
pub fn socket() -> Option<&'static Path> {
    SOCKET.get().map(PathBuf::as_path)
}

/// Listen for reports; each arrives on `send`, with somewhere to answer when
/// it's a browser call. Failing to listen leaves the tool out of new sessions
/// and nothing else.
pub fn listen(send: impl Fn(Message, Option<Answer>) + Send + Sync + 'static) -> std::io::Result<()> {
    let path = std::env::temp_dir().join(format!("chat-{}.sock", std::process::id()));
    let listener = local_socket::bind(&path)?;
    let _ = SOCKET.set(path);
    let send = std::sync::Arc::new(send);
    std::thread::Builder::new().name("worktree-tool".into()).spawn(move || {
        let gate = listener.gate();
        for stream in listener.incoming().flatten() {
            // A browser call can take a while: one thread each, so reports aren't held up.
            let (send, gate) = (send.clone(), gate.clone());
            let _ = std::thread::Builder::new().name("worktree-tool-call".into()).spawn(move || {
                if gate.admits(&stream) {
                    answer(&stream, &*send)
                }
            });
        }
    })?;
    Ok(())
}

fn answer(stream: &Stream, send: &dyn Fn(Message, Option<Answer>)) {
    let mut line = String::new();
    if BufReader::new(stream).read_line(&mut line).is_err() {
        return;
    }
    let reply = match serde_json::from_str::<Message>(&line) {
        Ok(message @ (Message::Browser { .. } | Message::Threads { .. })) => {
            let (tx, rx) = std::sync::mpsc::channel();
            send(message, Some(tx));
            let reply = rx.recv_timeout(BROWSER_WAIT).unwrap_or_else(|_| BrowserReply::error("The app didn't finish that in time."));
            serde_json::to_string(&reply).unwrap_or_default() + "\n"
        }
        Ok(message) => {
            send(message, None);
            "ok\n".to_owned()
        }
        Err(_) => "bad report\n".to_owned(),
    };
    let mut stream = stream;
    let _ = stream.write_all(reply.as_bytes());
}

/// Remove the socket as the app quits.
pub fn cleanup() {
    if let Some(path) = socket() {
        let _ = std::fs::remove_file(path);
    }
}

/// The arguments the agent starts the tool server with.
pub fn args(socket: &Path, thread: usize, folders: &[PathBuf]) -> Vec<String> {
    let mut args = vec![FLAG.to_owned(), socket.to_string_lossy().into_owned(), thread.to_string()];
    args.extend(folders.iter().map(|f| f.to_string_lossy().into_owned()));
    args
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_owned())
}

/// A checkout's top level and the repository it belongs to, both absolute.
fn checkout(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let out = git(dir, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"])?;
    let mut lines = out.lines();
    let top = dunce::canonicalize(lines.next()?).ok()?;
    let common = dunce::canonicalize(lines.next()?).ok()?;
    Some((top, common))
}

/// Which project folder `worktree` belongs to, and whether it is that folder's
/// own checkout. `folder`, when given, picks among several.
pub fn resolve(folders: &[PathBuf], folder: Option<&str>, worktree: &str) -> Result<Report, String> {
    let path = Path::new(worktree);
    if !path.is_absolute() {
        return Err(format!("`worktree` must be an absolute path, not {worktree:?}."));
    }
    let (top, common) = checkout(path).ok_or_else(|| format!("{worktree} is not inside a Git checkout."))?;
    let wanted = folder.map(|f| dunce::canonicalize(f).unwrap_or_else(|_| PathBuf::from(f)));
    let mut matches = folders.iter().filter_map(|f| {
        let (own, repo) = checkout(f)?;
        let named = wanted.as_ref().is_none_or(|w| dunce::canonicalize(f).is_ok_and(|c| &c == w));
        (repo == common && named).then(|| (f.clone(), own))
    });
    let Some((folder, own)) = matches.next() else {
        let list = folders.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ");
        return Err(format!("{} is not a worktree of any project folder ({list}).", top.display()));
    };
    if matches.next().is_some() {
        return Err("Several project folders share this repository; pass `folder` to pick one.".into());
    }
    Ok(Report { thread: 0, folder, worktree: (top != own).then_some(top) })
}

/// Send one message and read the app's one-line answer.
pub fn exchange(socket: &Path, message: &Message) -> Result<String, String> {
    let mut stream = local_socket::connect(socket).map_err(|e| format!("The app isn't listening: {e}"))?;
    let mut line = serde_json::to_string(message).map_err(|e| e.to_string())?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply).map_err(|e| e.to_string())?;
    Ok(reply)
}

fn send(socket: &Path, message: &Message) -> Result<(), String> {
    let reply = exchange(socket, message)?;
    if reply.trim() == "ok" { Ok(()) } else { Err(reply.trim().to_owned()) }
}

fn send_browser(socket: &Path, thread: usize, call: BrowserCall) -> BrowserReply {
    exchange(socket, &Message::Browser { thread, call })
        .and_then(|reply| serde_json::from_str(&reply).map_err(|_| format!("The app answered oddly: {}", reply.trim())))
        .unwrap_or_else(BrowserReply::error)
}

fn send_threads(socket: &Path, thread: usize, call: crate::thread_tool::ThreadCall) -> BrowserReply {
    exchange(socket, &Message::Threads { thread, call })
        .and_then(|reply| serde_json::from_str(&reply).map_err(|_| format!("The app answered oddly: {}", reply.trim())))
        .unwrap_or_else(BrowserReply::error)
}

/// The browser tools, as the agent sees them.
pub fn describe_browser() -> Vec<Value> {
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({"name": name, "description": description, "inputSchema": {"type": "object", "properties": properties, "required": required}})
    };
    vec![
        tool(
            "browser_open",
            "Open a page in the browser tab beside the chat in the user's app, where the user sees it too. Use it to \
             look at what you're building: a dev server (`localhost:5173` or `:5173`), a file in the project (a path, \
             relative to the project or absolute), or any URL. Reuses this thread's browser tab unless `new_tab` is set. \
             Waits for the page to load and says what loaded, with any console errors.",
            json!({
                "url": {"type": "string", "description": "A URL, `localhost:PORT`, `:PORT`, or a file path."},
                "new_tab": {"type": "boolean", "description": "Open in a new tab instead of this thread's."}
            }),
            &["url"],
        ),
        tool("browser_reload", "Reload this thread's browser tab, for example after changing the files it shows, and wait for it to load.", json!({}), &[]),
        tool(
            "browser_screenshot",
            "See this thread's browser tab as the user does: a picture of the visible page, or of one element (scrolled \
             into view) when `selector` is given. Use it to check layout and styling after a change.",
            json!({"selector": {"type": "string", "description": "A CSS selector for one element to picture."}}),
            &[],
        ),
        tool(
            "browser_console",
            "Read the console output and uncaught errors of the page in this thread's browser tab, since it last loaded.",
            json!({
                "errors_only": {"type": "boolean", "description": "Only errors."},
                "clear": {"type": "boolean", "description": "Forget the lines read, so the next call shows only new ones."}
            }),
            &[],
        ),
        tool(
            "canvas_create",
            "Start a prototyping canvas: a board of screens (artboards) the user sees beside the chat, like a design \
             tool. Use it whenever the user asks for screens, mockups, a prototype or a design to look at. Makes \
             .chat/canvases/<name>/ in the project with canvas.json, tokens.css and kit.css, opens it in the browser \
             tab, and returns the framework to follow: read it before writing anything. The screens are HTML, \
             even for a native mobile app: get the native look in HTML, never by building and screenshotting a real \
             app (Xcode, SwiftUI, Android, Flutter, React Native).",
            json!({
                "name": {"type": "string", "description": "A short name for what's designed, e.g. \"Recipe app\"."},
                "platform": {"type": "string", "enum": ["mobile", "web"], "description": "A phone/tablet app, or a website/web app."}
            }),
            &["name", "platform"],
        ),
        tool(
            "canvas_open",
            "Open a prototyping canvas in the browser tab and report it: its screens in order, where each links, and \
             problems to fix (missing files, broken links, unknown frames). Use it to continue work on a canvas and to \
             check one after changing it.",
            json!({"canvas": {"type": "string", "description": "The canvas's name, folder name, or path."}}),
            &["canvas"],
        ),
        tool(
            "canvas_screenshot",
            "See a prototyping canvas: one screen exactly at its frame's size when `artboard` is given, or else the \
             whole board with its flow arrows. Use it to check screens look right after writing them.",
            json!({
                "canvas": {"type": "string", "description": "The canvas's name or path; the one open in this thread's browser tab if left out."},
                "artboard": {"type": "string", "description": "The id of one screen to picture."}
            }),
            &[],
        ),
        tool(
            "browser_eval",
            "Run JavaScript in the page in this thread's browser tab: query the DOM, click, fill in forms, read state. \
             `script` is the body of an async function: `await` works, and what it `return`s comes back as JSON. \
             Thrown errors come back as errors. It runs with the page's own access, so leave the user's \
             signed-in sites alone unless they ask.",
            json!({"script": {"type": "string", "description": "e.g. `document.querySelector('h1').click(); return document.title;`"}}),
            &["script"],
        ),
    ]
}

/// A browser tool's call as the app takes it, or why the arguments won't do.
pub fn browser_call(name: &str, args: &Value) -> Option<Result<BrowserCall, String>> {
    let text = |key: &str| args[key].as_str().map(str::to_owned);
    let flag = |key: &str| args[key].as_bool().unwrap_or(false);
    Some(match name {
        "browser_open" => text("url").map(|url| BrowserCall::Open { url, new_tab: flag("new_tab") }).ok_or_else(|| "`url` is required.".to_owned()),
        "browser_reload" => Ok(BrowserCall::Reload),
        "browser_screenshot" => Ok(BrowserCall::Screenshot { selector: text("selector").filter(|s| !s.trim().is_empty()) }),
        "browser_console" => Ok(BrowserCall::Console { errors_only: flag("errors_only"), clear: flag("clear") }),
        "browser_eval" => text("script").filter(|s| !s.trim().is_empty()).map(|script| BrowserCall::Eval { script }).ok_or_else(|| "`script` is required.".to_owned()),
        "canvas_create" => match (text("name").filter(|n| !n.trim().is_empty()), text("platform")) {
            (Some(name), Some(platform)) if platform == "mobile" || platform == "web" => Ok(BrowserCall::CanvasCreate { name, platform }),
            (None, _) => Err("`name` is required.".to_owned()),
            _ => Err("`platform` must be \"mobile\" or \"web\".".to_owned()),
        },
        "canvas_open" => text("canvas").filter(|c| !c.trim().is_empty()).map(|canvas| BrowserCall::CanvasOpen { canvas }).ok_or_else(|| "`canvas` is required.".to_owned()),
        "canvas_screenshot" => Ok(BrowserCall::CanvasScreenshot {
            canvas: text("canvas").filter(|c| !c.trim().is_empty()),
            artboard: text("artboard").filter(|a| !a.trim().is_empty()),
        }),
        _ => return None,
    })
}

fn browser_result(reply: BrowserReply) -> Value {
    let mut content = vec![json!({"type": "text", "text": reply.text})];
    if let Some(data) = reply.image {
        content.push(json!({"type": "image", "data": data, "mimeType": "image/png"}));
    }
    json!({"content": content, "isError": reply.error})
}

/// A title as the agent gave it, on one line and not too long.
fn clean_title(title: &str) -> Result<String, String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err("`title` must not be empty.".into());
    }
    Ok(match title.char_indices().nth(TITLE_LIMIT) {
        Some((at, _)) => format!("{}…", title[..at].trim_end()),
        None => title,
    })
}

fn describe_title() -> Value {
    json!({
        "name": TITLE_TOOL,
        "description": "Rename this chat thread in the user's app. The title is what the user sees in their thread \
            list, so keep it short and specific. Call this when the user asks you to name or rename the thread, or \
            once the thread's subject is clear (for example an issue key and summary).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "The new title, on one line."}
            },
            "required": ["title"]
        }
    })
}

pub fn describe_worktree() -> Value {
    json!({
        "name": TOOL,
        "description": "Tell the user's app which Git worktree you are working in. Call this whenever you start \
            making changes in a worktree other than a project folder itself (for example after `git worktree add`), \
            once for each project folder involved, so the user's Changes panel shows that worktree for this thread. \
            Call it with the project folder's own path to go back to it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "worktree": {"type": "string", "description": "Absolute path of the worktree checkout you are working in."},
                "folder": {"type": "string", "description": "The project folder this worktree belongs to. Only needed when several project folders share one repository."}
            },
            "required": ["worktree"]
        }
    })
}

/// Answer one JSON-RPC message; `None` for notifications.
fn handle(message: &Value, socket: &Path, thread: usize, folders: &[PathBuf]) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "chat", "version": env!("CARGO_PKG_VERSION")},
            "instructions": crate::thread_tool::INSTRUCTIONS,
        }),
        "ping" => json!({}),
        "tools/list" => {
            let mut tools = vec![describe_title()];
            if !folders.is_empty() {
                tools.push(describe_worktree());
            }
            tools.extend(describe_browser());
            tools.extend(crate::thread_tool::describe());
            json!({"tools": tools})
        }
        "tools/call" if crate::thread_tool::parse(message["params"]["name"].as_str().unwrap_or_default(), &Value::Null).is_some() => {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            match crate::thread_tool::parse(name, &message["params"]["arguments"]) {
                Some(Ok(call)) => browser_result(send_threads(socket, thread, call)),
                Some(Err(why)) => tool_result(Err(why)),
                None => tool_result(Err(format!("Unknown tool {name}."))),
            }
        }
        "tools/call" if message["params"]["name"].as_str().is_some_and(|n| n.starts_with("browser_") || n.starts_with("canvas_")) => {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            match browser_call(name, &message["params"]["arguments"]) {
                Some(Ok(call)) => browser_result(send_browser(socket, thread, call)),
                Some(Err(why)) => tool_result(Err(why)),
                None => tool_result(Err(format!("Unknown tool {name}."))),
            }
        }
        "tools/call" if message["params"]["name"] == TITLE_TOOL => {
            let outcome = match message["params"]["arguments"]["title"].as_str() {
                None => Err("`title` is required.".to_owned()),
                Some(title) => clean_title(title).and_then(|title| {
                    send(socket, &Message::Title { thread, title: title.clone() })?;
                    Ok(format!("Renamed this thread to {title:?}."))
                }),
            };
            tool_result(outcome)
        }
        "tools/call" if message["params"]["name"] == TOOL => {
            let args = &message["params"]["arguments"];
            let outcome = match args["worktree"].as_str() {
                None => Err("`worktree` is required.".to_owned()),
                Some(worktree) => resolve(folders, args["folder"].as_str(), worktree).and_then(|mut report| {
                    report.thread = thread;
                    send(socket, &Message::Worktree(report.clone()))?;
                    Ok(match &report.worktree {
                        Some(w) => format!("Recorded: {} is being worked on in {}.", report.folder.display(), w.display()),
                        None => format!("Recorded: back to working in {} itself.", report.folder.display()),
                    })
                }),
            };
            tool_result(outcome)
        }
        _ => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method {method}")}})),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tool_result(outcome: Result<String, String>) -> Value {
    let (text, error) = match outcome {
        Ok(text) => (text, false),
        Err(text) => (text, true),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": error})
}

/// Run as the tool server: `FLAG socket thread folder…`, MCP over stdio.
pub fn serve(args: &[String]) {
    let (Some(socket), Some(thread)) = (args.first(), args.get(1).and_then(|t| t.parse().ok())) else {
        eprintln!("usage: chat {FLAG} <socket> <thread> <folder>…");
        std::process::exit(2);
    };
    let folders: Vec<PathBuf> = args[2..].iter().map(PathBuf::from).collect();
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(reply) = handle(&message, Path::new(socket), thread, &folders) {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "chat-wt-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("main")).unwrap();
        let main = root.join("main");
        for args in [
            &["init", "-q"][..],
            &["-c", "user.name=T", "-c", "user.email=t@e", "commit", "-q", "--allow-empty", "-m", "x"],
            &["worktree", "add", "-q", "-b", "side", "../side"],
        ] {
            assert!(Command::new("git").arg("-C").arg(&main).args(args).status().unwrap().success());
        }
        dunce::canonicalize(root).unwrap()
    }

    #[test]
    fn resolves_worktrees_to_their_project_folder() {
        let root = repo();
        let folders = vec![root.join("main")];
        let side = root.join("side");
        let report = resolve(&folders, None, side.to_str().unwrap()).unwrap();
        assert_eq!((report.folder, report.worktree), (root.join("main"), Some(side.clone())));
        // The folder itself clears the report.
        let report = resolve(&folders, None, root.join("main").to_str().unwrap()).unwrap();
        assert_eq!(report.worktree, None);
        assert!(resolve(&folders, None, "relative").is_err());
        assert!(resolve(&folders, None, std::env::temp_dir().to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn speaks_enough_mcp() {
        let folders = vec![PathBuf::from("/nope")];
        let init = handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["instructions"], crate::thread_tool::INSTRUCTIONS);
        assert!(handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), Path::new("/nope"), 1, &folders).is_none());
        let list = handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}), Path::new("/nope"), 1, &folders).unwrap();
        let names: Vec<_> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].clone()).collect();
        assert_eq!(
            names,
            [
                TITLE_TOOL, TOOL, "browser_open", "browser_reload", "browser_screenshot", "browser_console", "canvas_create", "canvas_open",
                "canvas_screenshot", "browser_eval", "thread_list", "thread_search", "thread_read", "thread_send", "thread_wait",
                "thread_interrupt", "thread_launch", "create_threads", "delegate_task", "task_status", "task_cancel"
            ]
        );
        let bare = handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}), Path::new("/nope"), 1, &[]).unwrap();
        assert_eq!(bare["result"]["tools"].as_array().unwrap().len(), 20);
        // A thread tool's bad arguments are answered here; a good call goes to the app.
        let bad = handle(&json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "thread_send", "arguments": {"threadId": 2}}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(bad["result"]["isError"], true);
        assert_eq!(bad["result"]["content"][0]["text"], "`message` is required.");
        let away = handle(&json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "thread_list", "arguments": {}}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(away["result"]["isError"], true, "no app to answer: {away}");
        let call = handle(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": TOOL, "arguments": {}}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(call["result"]["isError"], true);
        let call = handle(&json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": TITLE_TOOL, "arguments": {"title": "  "}}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(call["result"]["isError"], true);
    }

    #[test]
    fn reads_browser_calls() {
        assert_eq!(browser_call("browser_open", &json!({"url": ":5173"})), Some(Ok(BrowserCall::Open { url: ":5173".into(), new_tab: false })));
        assert!(matches!(browser_call("browser_open", &json!({})), Some(Err(_))));
        assert_eq!(browser_call("browser_screenshot", &json!({"selector": " "})), Some(Ok(BrowserCall::Screenshot { selector: None })));
        assert!(matches!(browser_call("browser_eval", &json!({"script": ""})), Some(Err(_))));
        assert_eq!(browser_call("browser_nope", &json!({})), None);
        assert_eq!(
            browser_call("canvas_create", &json!({"name": "Recipes", "platform": "web"})),
            Some(Ok(BrowserCall::CanvasCreate { name: "Recipes".into(), platform: "web".into() }))
        );
        assert!(matches!(browser_call("canvas_create", &json!({"name": "Recipes", "platform": "watch"})), Some(Err(_))));
        assert_eq!(browser_call("canvas_screenshot", &json!({"artboard": "home"})), Some(Ok(BrowserCall::CanvasScreenshot { canvas: None, artboard: Some("home".into()) })));
        // What crosses the socket reads back the same.
        let message = Message::Browser { thread: 3, call: BrowserCall::Console { errors_only: true, clear: false } };
        assert_eq!(serde_json::from_str::<Message>(&serde_json::to_string(&message).unwrap()).unwrap(), message);
    }

    #[test]
    fn browser_calls_wait_for_the_app() {
        let socket = std::env::temp_dir().join(format!("chat-bt-{}.sock", std::process::id()));
        let listener = local_socket::bind(&socket).unwrap();
        // A stand-in app: answers a browser call with a picture, a report with ok.
        std::thread::spawn(move || {
            let gate = listener.gate();
            for stream in listener.incoming().flatten().filter(|s| gate.admits(s)).take(2) {
                answer(&stream, &|message, reply| {
                    if let (Message::Browser { call: BrowserCall::Screenshot { .. }, .. }, Some(reply)) = (message, reply) {
                        let _ = reply.send(BrowserReply { text: "Looks fine.".into(), image: Some("iVBOR".into()), error: false });
                    }
                });
            }
        });
        let result = handle(&json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "browser_screenshot", "arguments": {}}}), &socket, 1, &[]).unwrap();
        assert_eq!(result["result"]["content"][0]["text"], "Looks fine.");
        assert_eq!(result["result"]["content"][1], json!({"type": "image", "data": "iVBOR", "mimeType": "image/png"}));
        assert_eq!(send(&socket, &Message::Title { thread: 1, title: "x".into() }), Ok(()));
        let _ = std::fs::remove_file(socket);
    }

    #[test]
    fn cleans_titles() {
        assert_eq!(clean_title("  ENG-1166:\n Highlight  memo ").unwrap(), "ENG-1166: Highlight memo");
        assert!(clean_title(" \n ").is_err());
        let long = clean_title(&"a".repeat(200)).unwrap();
        assert_eq!(long.chars().count(), TITLE_LIMIT + 1);
    }
}
