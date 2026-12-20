//! Talking MCP to one server: JSON-RPC over a program's standard input and
//! output, or over Streamable HTTP. Only what an agent needs: the handshake,
//! listing and calling tools, listing and reading resources. A server's own
//! requests are answered (`ping`, `roots/list`) or politely refused.
use super::config::Transport;
use futures::channel::oneshot;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio as Piped,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// The protocol version asked for; a server may answer with an older one it speaks.
pub const PROTOCOL: &str = "2025-06-18";
/// The longest line or body read from a server.
const MESSAGE_BYTES: usize = 32 * 1024 * 1024;
/// How much of what a program printed to stderr is kept, to say why it stopped.
const STDERR_BYTES: usize = 4 * 1024;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// An open connection to a server.
pub struct Conn {
    kind: Kind,
    next: AtomicU64,
    /// The server said its tools changed.
    pub changed: Arc<AtomicBool>,
    roots: Vec<PathBuf>,
}

enum Kind {
    Stdio(Stdio),
    Http(Http),
}

struct Stdio {
    stdin: Arc<tokio::sync::Mutex<tokio::process::ChildStdin>>,
    pending: Pending,
    /// Why it stopped, once it has.
    closed: Arc<Mutex<Option<String>>>,
    _child: tokio::process::Child,
    group: i32,
}

struct Http {
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    session: Mutex<Option<String>>,
    version: Mutex<Option<String>>,
}

impl Drop for Stdio {
    fn drop(&mut self) {
        // The server and whatever it started go with the connection.
        #[cfg(unix)]
        if self.group > 1 {
            // Safety: a plain system call on a process group this connection created.
            unsafe { libc::killpg(self.group, libc::SIGTERM) };
        }
    }
}

/// A message the server sent, sorted.
enum Incoming {
    Response(u64, Result<Value, String>),
    Request(Value, String, Value),
    Notification(String),
}

fn sort(message: Value) -> Option<Incoming> {
    let method = message["method"].as_str().map(str::to_string);
    match (message.get("id").filter(|id| !id.is_null()), method) {
        (Some(id), Some(method)) => Some(Incoming::Request(id.clone(), method, message["params"].clone())),
        (Some(id), None) => {
            let id = id.as_u64().or_else(|| id.as_str().and_then(|s| s.parse().ok()))?;
            let result = match message.get("error") {
                Some(error) => Err(error["message"].as_str().map_or_else(|| error.to_string(), str::to_string)),
                None => Ok(message["result"].clone()),
            };
            Some(Incoming::Response(id, result))
        }
        (None, Some(method)) => Some(Incoming::Notification(method)),
        (None, None) => None,
    }
}

/// What to answer a request from the server with.
fn answer(id: Value, method: &str, roots: &[PathBuf]) -> Value {
    match method {
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "roots/list" => {
            let roots: Vec<Value> = roots
                .iter()
                .map(|root| json!({ "uri": format!("file://{}", root.to_string_lossy()), "name": root.file_name().map(|n| n.to_string_lossy().into_owned()) }))
                .collect();
            json!({ "jsonrpc": "2.0", "id": id, "result": { "roots": roots } })
        }
        _ => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Chat doesn't support `{method}`.") } }),
    }
}

impl Conn {
    /// Start or reach the server, without the handshake. `roots` are the
    /// project's folders: a program runs in the first, and they are what
    /// `roots/list` answers.
    pub async fn open(transport: &Transport, roots: &[PathBuf]) -> Result<Self, String> {
        let changed: Arc<AtomicBool> = Arc::default();
        let kind = match transport {
            Transport::Stdio { command, args, env } => Kind::Stdio(Self::spawn(command, args, env, roots.first().map(PathBuf::as_path), changed.clone(), roots.to_vec()).await?),
            Transport::Http { url, headers } => {
                let _ = rustls::crypto::ring::default_provider().install_default();
                let client = reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(15))
                    .redirect(reqwest::redirect::Policy::limited(3))
                    .user_agent(concat!("Chat/", env!("CARGO_PKG_VERSION")))
                    .build()
                    .map_err(|e| e.to_string())?;
                let headers = headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                Kind::Http(Http { client, url: url.clone(), headers, session: Mutex::default(), version: Mutex::default() })
            }
        };
        Ok(Self { kind, next: AtomicU64::new(1), changed, roots: roots.to_vec() })
    }

    async fn spawn(command: &str, args: &[String], env: &std::collections::BTreeMap<String, String>, cwd: Option<&Path>, changed: Arc<AtomicBool>, roots: Vec<PathBuf>) -> Result<Stdio, String> {
        let path = tokio::task::spawn_blocking(crate::agent::shell_path).await.ok().flatten();
        let mut process = tokio::process::Command::new(command);
        process.args(args).stdin(Piped::piped()).stdout(Piped::piped()).stderr(Piped::piped()).kill_on_drop(true);
        if let Some(path) = path {
            process.env("PATH", path);
        }
        process.envs(env);
        if let Some(cwd) = cwd {
            process.current_dir(cwd);
        }
        #[cfg(unix)]
        process.process_group(0);
        let mut child = process.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("`{command}` wasn't found on the PATH."),
            kind => format!("`{command}` couldn't be started: {kind}."),
        })?;
        let group = child.id().map_or(0, |pid| pid as i32);
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().ok_or("no input to write to")?));
        let stdout = child.stdout.take().ok_or("no output to read")?;
        let stderr = child.stderr.take();
        let pending: Pending = Arc::default();
        let closed: Arc<Mutex<Option<String>>> = Arc::default();
        let printed: Arc<Mutex<String>> = Arc::default();
        if let Some(mut stderr) = stderr {
            let printed = printed.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0_u8; 4096];
                while let Ok(n) = stderr.read(&mut buffer).await {
                    if n == 0 {
                        break;
                    }
                    let mut kept = printed.lock().unwrap_or_else(|e| e.into_inner());
                    kept.push_str(&String::from_utf8_lossy(&buffer[..n]));
                    let over = kept.len().saturating_sub(STDERR_BYTES);
                    if over > 0 {
                        let cut = (over..kept.len()).find(|i| kept.is_char_boundary(*i)).unwrap_or(kept.len());
                        kept.drain(..cut);
                    }
                }
            });
        }
        let (reader_pending, reader_closed, writer) = (pending.clone(), closed.clone(), stdin.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                let read = (&mut lines).take(MESSAGE_BYTES as u64).read_until(b'\n', &mut line).await;
                if !matches!(read, Ok(n) if n > 0) {
                    break;
                }
                let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
                match sort(message) {
                    Some(Incoming::Response(id, result)) => {
                        if let Some(waiting) = reader_pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                            let _ = waiting.send(result);
                        }
                    }
                    Some(Incoming::Request(id, method, _)) => {
                        let reply = answer(id, &method, &roots).to_string() + "\n";
                        let _ = writer.lock().await.write_all(reply.as_bytes()).await;
                    }
                    Some(Incoming::Notification(method)) if method == "notifications/tools/list_changed" => changed.store(true, Ordering::SeqCst),
                    _ => {}
                }
            }
            // It stopped: whoever waits is told why, in the server's own last words.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let said = printed.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
            let why = if said.is_empty() { "The server stopped.".to_string() } else { format!("The server stopped: {}", said.lines().last().unwrap_or_default()) };
            *reader_closed.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.clone());
            for (_, waiting) in reader_pending.lock().unwrap_or_else(|e| e.into_inner()).drain() {
                let _ = waiting.send(Err(why.clone()));
            }
        });
        Ok(Stdio { stdin, pending, closed, _child: child, group })
    }

    /// Whether it is still there to ask.
    pub fn alive(&self) -> bool {
        match &self.kind {
            Kind::Stdio(stdio) => stdio.closed.lock().unwrap_or_else(|e| e.into_inner()).is_none(),
            Kind::Http(_) => true,
        }
    }

    /// The handshake: what the server is, and what it says about itself.
    pub async fn initialize(&self) -> Result<Value, String> {
        let result = self
            .request(
                "initialize",
                json!({ "protocolVersion": PROTOCOL, "capabilities": { "roots": { "listChanged": false } }, "clientInfo": { "name": "Chat", "version": env!("CARGO_PKG_VERSION") } }),
                Duration::from_secs(60),
            )
            .await?;
        if let Kind::Http(http) = &self.kind {
            *http.version.lock().unwrap_or_else(|e| e.into_inner()) = result["protocolVersion"].as_str().map(str::to_string);
        }
        self.notify("notifications/initialized", json!({})).await;
        Ok(result)
    }

    /// Ask the server something and wait for its answer, at most `limit`.
    pub async fn request(&self, method: &str, params: Value, limit: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let asked = async {
            match &self.kind {
                Kind::Stdio(stdio) => {
                    if let Some(why) = stdio.closed.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                        return Err(why);
                    }
                    let (tx, rx) = oneshot::channel();
                    stdio.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
                    let line = message.to_string() + "\n";
                    if stdio.stdin.lock().await.write_all(line.as_bytes()).await.is_err() {
                        stdio.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        return Err(stdio.closed.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| "The server stopped.".into()));
                    }
                    rx.await.unwrap_or_else(|_| Err("The server stopped.".into()))
                }
                Kind::Http(http) => self.post(http, &message, Some(id)).await,
            }
        };
        let answered = tokio::time::timeout(limit, asked).await;
        if answered.is_err() {
            if let Kind::Stdio(stdio) = &self.kind {
                stdio.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            }
            self.notify("notifications/cancelled", json!({ "requestId": id, "reason": "timed out" })).await;
        }
        answered.unwrap_or_else(|_| Err(format!("The server didn't answer `{method}` within {} s.", limit.as_secs())))
    }

    /// Tell the server something that needs no answer.
    pub async fn notify(&self, method: &str, params: Value) {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        match &self.kind {
            Kind::Stdio(stdio) => {
                let _ = stdio.stdin.lock().await.write_all((message.to_string() + "\n").as_bytes()).await;
            }
            Kind::Http(http) => {
                let _ = self.post(http, &message, None).await;
            }
        }
    }

    /// One exchange over HTTP: the answer as JSON, or read from an event stream until it arrives.
    async fn post(&self, http: &Http, message: &Value, id: Option<u64>) -> Result<Value, String> {
        let mut request = http.client.post(&http.url).header("Content-Type", "application/json").header("Accept", "application/json, text/event-stream").json(message);
        for (name, value) in &http.headers {
            request = request.header(name, value);
        }
        if let Some(session) = http.session.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            request = request.header("Mcp-Session-Id", session);
        }
        if let Some(version) = http.version.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            request = request.header("MCP-Protocol-Version", version);
        }
        let response = request.send().await.map_err(|e| format!("The server couldn't be reached: {}.", crate::chatgpt::network_error(e)))?;
        if let Some(session) = response.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *http.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session.to_string());
        }
        let status = response.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(format!(
                "The server wants you to sign in (HTTP {}). Chat can't sign in to MCP servers yet: give it a token in the server's headers.",
                status.as_u16()
            ));
        }
        let Some(id) = id else { return Ok(Value::Null) };
        if !status.is_success() {
            let body = String::from_utf8_lossy(&crate::chatgpt::read_bounded(response, 2048).await).trim().to_string();
            return Err(format!("The server answered HTTP {}{}", status.as_u16(), if body.is_empty() { String::new() } else { format!(": {}", crate::native_tools::clip_text(&body, 300)) }));
        }
        let streamed = response.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|t| t.contains("text/event-stream"));
        if !streamed {
            let body = crate::chatgpt::read_bounded(response, MESSAGE_BYTES).await;
            let value: Value = serde_json::from_slice(&body).map_err(|_| "The server's answer wasn't JSON.".to_string())?;
            // A batch, or the one answer.
            let messages = if value.is_array() { value.as_array().cloned().unwrap_or_default() } else { vec![value] };
            for message in messages {
                if let Some(Incoming::Response(got, result)) = sort(message)
                    && got == id
                {
                    return result;
                }
            }
            return Err("The server's answer didn't answer what was asked.".into());
        }
        let mut response = response;
        let mut decoder = crate::chatgpt::api::SseDecoder::default();
        let mut read = 0;
        while let Ok(Some(chunk)) = response.chunk().await {
            read += chunk.len();
            if read > MESSAGE_BYTES {
                return Err("The server's answer was too large.".into());
            }
            for data in decoder.push(&chunk) {
                let Ok(message) = serde_json::from_str::<Value>(&data) else { continue };
                match sort(message) {
                    Some(Incoming::Response(got, result)) if got == id => return result,
                    Some(Incoming::Request(request, method, _)) => {
                        let reply = answer(request, &method, &self.roots);
                        let _ = Box::pin(self.post(http, &reply, None)).await;
                    }
                    Some(Incoming::Notification(method)) if method == "notifications/tools/list_changed" => self.changed.store(true, Ordering::SeqCst),
                    _ => {}
                }
            }
        }
        Err("The server ended its answer without answering.".into())
    }
}

/// One tool a server offers.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Value,
    /// The server says calling it changes nothing.
    pub read_only: bool,
}

/// Every tool the server lists, page by page.
pub async fn list_tools(conn: &Conn) -> Result<Vec<Tool>, String> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..50 {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let page = conn.request("tools/list", params, Duration::from_secs(30)).await?;
        for tool in page["tools"].as_array().into_iter().flatten() {
            let Some(name) = tool["name"].as_str().filter(|n| !n.is_empty()) else { continue };
            let mut schema = tool["inputSchema"].clone();
            if !schema.is_object() {
                schema = json!({ "type": "object", "properties": {} });
            }
            if let Some(object) = schema.as_object_mut() {
                object.remove("$schema");
                object.entry("properties").or_insert_with(|| json!({}));
            }
            tools.push(Tool {
                name: name.to_string(),
                description: tool["description"].as_str().unwrap_or_default().to_string(),
                schema,
                read_only: tool["annotations"]["readOnlyHint"].as_bool().unwrap_or(false),
            });
        }
        cursor = page["nextCursor"].as_str().filter(|c| !c.is_empty()).map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(tools)
}

/// A tool's result as text for the model: its text parts, what its other
/// parts are, and its structured content when it has some.
pub fn result_text(result: &Value) -> String {
    let mut parts = Vec::new();
    for part in result["content"].as_array().into_iter().flatten() {
        match part["type"].as_str() {
            Some("text") => parts.push(part["text"].as_str().unwrap_or_default().to_string()),
            Some("image") | Some("audio") => parts.push(format!(
                "[{} ({}), {} bytes, not shown]",
                part["type"].as_str().unwrap_or_default(),
                part["mimeType"].as_str().unwrap_or("unknown type"),
                part["data"].as_str().map_or(0, |d| (d.len() * 3 / 4).saturating_sub(d.bytes().rev().take_while(|b| *b == b'=').count()))
            )),
            Some("resource") => {
                let resource = &part["resource"];
                match resource["text"].as_str() {
                    Some(text) => parts.push(format!("[resource {}]\n{text}", resource["uri"].as_str().unwrap_or_default())),
                    None => parts.push(format!("[resource {}, binary, not shown]", resource["uri"].as_str().unwrap_or_default())),
                }
            }
            Some("resource_link") => parts.push(format!("[resource link {} {}]", part["uri"].as_str().unwrap_or_default(), part["name"].as_str().unwrap_or_default())),
            _ => {}
        }
    }
    if parts.is_empty()
        && let Some(structured) = result.get("structuredContent").filter(|v| !v.is_null())
    {
        parts.push(structured.to_string());
    }
    parts.join("\n")
}

/// The stand-in server's script, for tests outside this crate.
#[cfg(any(test, feature = "test-support"))]
pub fn tests_server() -> &'static str {
    tests::SERVER
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    /// A stand-in MCP server, as a Perl script speaking JSON-RPC on stdio:
    /// two tools, one resource, `ping` sent to Chat, and a tool that says
    /// its list changed. Perl because every Mac has it.
    pub const SERVER: &str = r#"
use strict; use warnings; use JSON::PP; $| = 1;
my $json = JSON::PP->new->canonical;
sub send_msg { print $json->encode($_[0]), "\n"; }
while (my $line = <STDIN>) {
  my $m = eval { $json->decode($line) } or next;
  my $id = $m->{id}; my $method = $m->{method} // '';
  if (!defined $method || $method eq '') { next; }
  if ($method eq 'initialize') {
    send_msg({jsonrpc=>'2.0', id=>$id, result=>{protocolVersion=>'2025-06-18', capabilities=>{tools=>{listChanged=>JSON::PP::true}, resources=>{}}, serverInfo=>{name=>'stand-in', version=>'1'}, instructions=>'Use echo to repeat things.'}});
    send_msg({jsonrpc=>'2.0', id=>'srv-1', method=>'ping'});
  } elsif ($method eq 'tools/list') {
    if (!$m->{params}{cursor}) {
      send_msg({jsonrpc=>'2.0', id=>$id, result=>{tools=>[{name=>'echo', description=>'Say it back', inputSchema=>{'$schema'=>'x', type=>'object', properties=>{text=>{type=>'string'}}, required=>['text']}, annotations=>{readOnlyHint=>JSON::PP::true}}], nextCursor=>'2'}});
    } else {
      send_msg({jsonrpc=>'2.0', id=>$id, result=>{tools=>[{name=>'write.note', description=>'Write a note in the project', inputSchema=>{type=>'object', properties=>{text=>{type=>'string'}}}}]}});
    }
  } elsif ($method eq 'tools/call') {
    my $name = $m->{params}{name}; my $args = $m->{params}{arguments};
    if ($name eq 'echo') { send_msg({jsonrpc=>'2.0', id=>$id, result=>{content=>[{type=>'text', text=>"echo: $args->{text}"}, {type=>'image', mimeType=>'image/png', data=>'aGVsbG8='}]}}); }
    elsif ($name eq 'write.note') { open(my $f, '>', 'note.txt'); print $f $args->{text}; close $f; send_msg({jsonrpc=>'2.0', id=>$id, result=>{content=>[{type=>'text', text=>'written'}]}}); }
    elsif ($name eq 'slow') { sleep 30; }
    else { send_msg({jsonrpc=>'2.0', id=>$id, result=>{isError=>JSON::PP::true, content=>[{type=>'text', text=>"no tool $name"}]}}); }
  } elsif ($method eq 'resources/list') {
    send_msg({jsonrpc=>'2.0', id=>$id, result=>{resources=>[{uri=>'memo://today', name=>'today', mimeType=>'text/plain'}]}});
  } elsif ($method eq 'resources/read') {
    send_msg({jsonrpc=>'2.0', id=>$id, result=>{contents=>[{uri=>$m->{params}{uri}, mimeType=>'text/plain', text=>'Buy milk.'}]}});
  } elsif (defined $id) {
    send_msg({jsonrpc=>'2.0', id=>$id, error=>{code=>-32601, message=>"no $method"}});
  }
}
"#;

    /// The stand-in, as a server config, in `dir`.
    pub fn stand_in(dir: &Path) -> Transport {
        let script = dir.join("stand-in-mcp.pl");
        std::fs::write(&script, SERVER).unwrap();
        Transport::Stdio { command: "perl".into(), args: vec![script.to_string_lossy().into_owned()], env: Default::default() }
    }

    #[tokio::test]
    async fn a_stdio_server_is_shaken_hands_with_listed_and_called() {
        let dir = std::env::temp_dir().join(format!("chat-mcp-client-{}-{}", std::process::id(), crate::model::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let conn = Conn::open(&stand_in(&dir), std::slice::from_ref(&dir)).await.unwrap();
        let hello = conn.initialize().await.unwrap();
        assert_eq!((hello["serverInfo"]["name"].as_str(), hello["instructions"].as_str()), (Some("stand-in"), Some("Use echo to repeat things.")));
        // Both pages of tools, schemas tidied, the read-only hint kept.
        let tools = list_tools(&conn).await.unwrap();
        assert_eq!(tools.iter().map(|t| (t.name.as_str(), t.read_only)).collect::<Vec<_>>(), [("echo", true), ("write.note", false)]);
        assert!(tools[0].schema.get("$schema").is_none() && tools[0].schema["required"] == json!(["text"]));
        let said = conn.request("tools/call", json!({"name": "echo", "arguments": {"text": "hi"}}), Duration::from_secs(5)).await.unwrap();
        assert_eq!(result_text(&said), "echo: hi\n[image (image/png), 5 bytes, not shown]");
        // It runs in the project, which is its root.
        conn.request("tools/call", json!({"name": "write.note", "arguments": {"text": "noted"}}), Duration::from_secs(5)).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("note.txt")).unwrap(), "noted");
        let failed = conn.request("tools/call", json!({"name": "nope", "arguments": {}}), Duration::from_secs(5)).await.unwrap();
        assert_eq!((failed["isError"].as_bool(), result_text(&failed).as_str()), (Some(true), "no tool nope"));
        // A method it doesn't have is an error; one that takes too long is given up on.
        assert!(conn.request("prompts/list", json!({}), Duration::from_secs(5)).await.unwrap_err().contains("no prompts/list"));
        let slow = conn.request("tools/call", json!({"name": "slow", "arguments": {}}), Duration::from_millis(300)).await.unwrap_err();
        assert!(slow.contains("didn't answer"), "{slow}");
        // Gone, it says so to whoever asks next.
        drop(conn);
        let missing = Conn::open(&Transport::Stdio { command: "no-such-mcp-server-anywhere".into(), args: vec![], env: Default::default() }, &[]).await.err().unwrap();
        assert!(missing.contains("wasn't found"), "{missing}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_http_server_is_reached_with_its_headers_and_session_by_json_or_event_stream() {
        use crate::chatgpt::testing::{Fixture, json as reply, text};
        let fixture = Fixture::start().await;
        fixture.answer("POST", "/mcp", |request| {
            let body = request.json();
            let id = body["id"].clone();
            match body["method"].as_str().unwrap_or_default() {
                "initialize" => {
                    assert_eq!(request.header("authorization"), Some("Bearer k"));
                    reply(200, json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "remote"}}})).header("Mcp-Session-Id", "s-1")
                }
                "notifications/initialized" => text(202, ""),
                "tools/list" => {
                    assert_eq!((request.header("mcp-session-id"), request.header("mcp-protocol-version")), (Some("s-1"), Some("2025-06-18")));
                    let events = format!(
                        "event: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
                        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
                        json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [{"name": "run_sql", "inputSchema": {"type": "object"}}]}})
                    );
                    text(200, &events).header("Content-Type", "text/event-stream")
                }
                _ => text(401, "sign in"),
            }
        });
        let transport = Transport::Http { url: format!("{}/mcp", fixture.endpoints_base()), headers: [("Authorization".to_string(), "Bearer k".to_string())].into() };
        let conn = Conn::open(&transport, &[]).await.unwrap();
        assert_eq!(conn.initialize().await.unwrap()["serverInfo"]["name"], "remote");
        let tools = list_tools(&conn).await.unwrap();
        assert_eq!((tools[0].name.as_str(), &tools[0].schema), ("run_sql", &json!({"type": "object", "properties": {}})));
        assert!(conn.changed.load(Ordering::SeqCst), "a change heard on the way is kept");
        let refused = conn.request("tools/call", json!({"name": "run_sql"}), Duration::from_secs(5)).await.unwrap_err();
        assert!(refused.contains("wants you to sign in"), "{refused}");
    }
}
