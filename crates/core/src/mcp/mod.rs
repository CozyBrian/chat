//! MCP servers for Chat's own provider: found where the person already
//! configured them (see [`config`]), started when an OpenAI thread in a
//! project first works, kept running for every thread in it, and stopped
//! when the app quits. Each server's tools are offered to the model as a
//! namespace of their own, and each call goes through the same permission
//! rules as every other tool, by OpenCode's name for it: `<server>_<tool>`.
pub mod client;
pub mod config;

use client::{Conn, Tool};
use config::{Places, Spec, Transport};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};

/// How long a server gets to start and list its tools.
const START: Duration = Duration::from_secs(60);
/// How long a tool call may take.
pub const CALL: Duration = Duration::from_secs(300);

/// Where a server stands.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Starting,
    Ready { tools: Vec<Tool>, resources: bool, instructions: Option<String> },
    Failed(String),
}

/// One configured server for one project, and its connection when it has one.
pub struct Server {
    pub spec: Spec,
    /// The folders it works in: the project's, the main one first.
    pub roots: Vec<PathBuf>,
    state: Mutex<State>,
    conn: tokio::sync::Mutex<Option<Arc<Conn>>>,
}

impl Server {
    pub fn state(&self) -> State {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, state: State) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
        registry().changed();
    }

    /// Start it, shake hands and list what it has.
    async fn start(self: &Arc<Self>) {
        self.set(State::Starting);
        let started = tokio::time::timeout(START, async {
            let conn = Conn::open(&self.spec.transport, &self.roots).await?;
            let hello = conn.initialize().await?;
            let tools = client::list_tools(&conn).await?;
            Ok::<_, String>((conn, hello, tools))
        })
        .await
        .unwrap_or_else(|_| Err(format!("It didn't start within {} s.", START.as_secs())));
        match started {
            Ok((conn, hello, tools)) => {
                let resources = hello["capabilities"]["resources"].is_object();
                let instructions = hello["instructions"].as_str().map(|s| crate::native_tools::clip_text(s, 4000).to_string()).filter(|s| !s.trim().is_empty());
                *self.conn.lock().await = Some(Arc::new(conn));
                self.set(State::Ready { tools, resources, instructions });
            }
            Err(why) => self.set(State::Failed(why)),
        }
    }

    /// The connection, started again if the server stopped; its tools listed
    /// again if it said they changed.
    async fn conn(self: &Arc<Self>) -> Result<Arc<Conn>, String> {
        let live = self.conn.lock().await.clone().filter(|conn| conn.alive());
        let conn = match live {
            Some(conn) => conn,
            None => {
                Box::pin(self.start()).await;
                self.conn.lock().await.clone().ok_or_else(|| match self.state() {
                    State::Failed(why) => why,
                    _ => "The server isn't running.".to_string(),
                })?
            }
        };
        if conn.changed.swap(false, Ordering::SeqCst)
            && let Ok(tools) = client::list_tools(&conn).await
            && let State::Ready { resources, instructions, .. } = self.state()
        {
            self.set(State::Ready { tools, resources, instructions });
        }
        Ok(conn)
    }

    /// Call one of its tools.
    pub async fn call(self: &Arc<Self>, tool: &str, arguments: Value) -> Result<Value, String> {
        let conn = self.conn().await?;
        conn.request("tools/call", json!({ "name": tool, "arguments": arguments }), CALL).await
    }

    pub async fn resources(self: &Arc<Self>) -> Result<Value, String> {
        self.conn().await?.request("resources/list", json!({}), Duration::from_secs(30)).await
    }

    pub async fn read_resource(self: &Arc<Self>, uri: &str) -> Result<Value, String> {
        self.conn().await?.request("resources/read", json!({ "uri": uri }), Duration::from_secs(60)).await
    }
}

impl Server {
    /// A server that is up with these tools, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ready(name: &str, tools: Vec<Tool>) -> Arc<Self> {
        let spec = Spec {
            name: name.into(),
            transport: Transport::Http { url: "http://stub".into(), headers: Default::default() },
            source: config::Source::Chat,
            disabled: false,
            needs_approval: false,
            hidden_by: None,
        };
        Arc::new(Self { spec, roots: Vec::new(), state: Mutex::new(State::Ready { tools, resources: false, instructions: None }), conn: Default::default() })
    }
}

/// Every server started in this app, by what makes it the one it is.
pub struct Registry {
    servers: Mutex<HashMap<String, Arc<Server>>>,
    watchers: Mutex<Vec<UnboundedSender<()>>>,
}

pub fn registry() -> &'static Registry {
    static REGISTRY: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| Registry { servers: Mutex::default(), watchers: Mutex::default() })
}

/// What a server is for one project: its config, and where it runs. Two
/// projects each get their own copy of a server that runs a program.
fn identity(spec: &Spec, roots: &[PathBuf]) -> String {
    let place = match spec.transport {
        Transport::Stdio { .. } => roots.first().map(|r| r.to_string_lossy().into_owned()).unwrap_or_default(),
        Transport::Http { .. } => String::new(),
    };
    format!("{}\u{0}{}\u{0}{place}", spec.key(), serde_json::to_string(&spec.transport).unwrap_or_default())
}

impl Registry {
    /// Be told whenever a server's state changes.
    pub fn watch(&self) -> UnboundedReceiver<()> {
        let (tx, rx) = unbounded();
        self.watchers.lock().unwrap_or_else(|e| e.into_inner()).push(tx);
        rx
    }

    fn changed(&self) {
        self.watchers.lock().unwrap_or_else(|e| e.into_inner()).retain(|tx| tx.unbounded_send(()).is_ok());
    }

    /// The servers configured for work in `roots` (a project's folders, the
    /// main one first; empty for none), every one, usable or not. Those that
    /// can be used and haven't been started are started, in the background.
    pub fn ensure(&self, places: &Places, roots: &[PathBuf]) -> Vec<(Spec, Option<Arc<Server>>)> {
        let specs = config::servers(places, roots.first().map(PathBuf::as_path));
        let mut started = Vec::new();
        let mut found = Vec::new();
        {
            let mut servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
            for spec in specs {
                if !spec.usable() {
                    found.push((spec, None));
                    continue;
                }
                let key = identity(&spec, roots);
                let server = servers
                    .entry(key)
                    .or_insert_with(|| {
                        let server = Arc::new(Server { spec: spec.clone(), roots: roots.to_vec(), state: Mutex::new(State::Starting), conn: Default::default() });
                        started.push(server.clone());
                        server
                    })
                    .clone();
                found.push((spec, Some(server)));
            }
        }
        if !started.is_empty() {
            self.changed();
        }
        for server in started {
            crate::chatgpt::runtime().spawn(async move { server.start().await });
        }
        found
    }

    /// Start a server again, from nothing.
    pub fn restart(&self, server: &Arc<Server>) {
        let server = server.clone();
        crate::chatgpt::runtime().spawn(async move {
            *server.conn.lock().await = None;
            server.start().await;
        });
    }

    /// Stop every server: the app is quitting.
    pub fn shutdown(&self) {
        let servers: Vec<Arc<Server>> = self.servers.lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, s)| s).collect();
        for server in servers {
            if let Ok(mut conn) = server.conn.try_lock() {
                conn.take();
            }
        }
    }
}

/// Wait until none of `servers` is still starting, or `limit` has passed.
pub async fn settled(servers: &[Arc<Server>], limit: Duration) {
    let _ = tokio::time::timeout(limit, async {
        while servers.iter().any(|s| s.state() == State::Starting) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

/// A name OpenAI takes for a function or a namespace: letters, digits, `_`
/// and `-`, at most 64 of them (OpenCode's `normalizedName`, bounded).
pub fn normalized(name: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    name.chars().take(64).collect()
}

/// What an MCP session's servers are, for one workspace: where they are
/// configured and the project's folders.
#[derive(Clone, Debug)]
pub struct Scope {
    pub places: Places,
}

impl Scope {
    pub fn real() -> Self {
        Self { places: Places::real() }
    }
    pub fn at(places: Places) -> Self {
        Self { places }
    }
    /// The servers for `roots`, started if need be.
    pub fn servers(&self, roots: &[PathBuf]) -> Vec<Arc<Server>> {
        registry().ensure(&self.places, roots).into_iter().filter_map(|(_, server)| server).collect()
    }
}

/// The servers configured for `project`, for the settings page, each with
/// the running server when it has been started. Looking starts nothing.
pub fn statuses(project: Option<&Path>) -> Vec<(Spec, Option<Arc<Server>>)> {
    let roots: Vec<PathBuf> = project.map(Path::to_path_buf).into_iter().collect();
    let servers = registry().servers.lock().unwrap_or_else(|e| e.into_inner());
    config::servers(&Places::real(), project)
        .into_iter()
        .map(|spec| {
            let running = servers.get(&identity(&spec, &roots)).cloned();
            (spec, running)
        })
        .collect()
}

/// Start the servers configured for `project` that aren't running, as a thread would.
pub fn start(project: Option<&Path>) {
    let roots: Vec<PathBuf> = project.map(Path::to_path_buf).into_iter().collect();
    registry().ensure(&Places::real(), &roots);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Connect to one of the person's own servers by name and list its tools,
    /// calling none: `CHAT_MCP_LIVE=<name> cargo test -p chat-core --lib live_server -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "reaches a server from the person's own configuration"]
    async fn live_server_lists_its_tools() {
        let Ok(name) = std::env::var("CHAT_MCP_LIVE") else { return };
        let spec = config::servers(&Places::real(), None).into_iter().find(|s| s.name == name && s.hidden_by.is_none()).expect("a server by that name");
        println!("{} from {} · {}", spec.name, spec.source.name(), spec.transport.summary());
        let conn = Conn::open(&spec.transport, &[]).await.expect("it starts");
        let hello = conn.initialize().await.expect("it shakes hands");
        println!("protocol {} · {}", hello["protocolVersion"], hello["serverInfo"]);
        let tools = client::list_tools(&conn).await.expect("it lists its tools");
        println!("{} tools: {}", tools.len(), tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "));
        assert!(!tools.is_empty());
    }

    #[test]
    fn names_are_ones_openai_takes() {
        assert_eq!(normalized("chrome-devtools"), "chrome-devtools");
        assert_eq!(normalized("write.note"), "write_note");
        assert_eq!(normalized("Neon MCP/π"), "Neon_MCP__");
        assert_eq!(normalized(&"x".repeat(80)).len(), 64);
    }

    #[tokio::test]
    async fn a_server_is_started_once_for_its_project_and_again_if_it_stops() {
        let dir = std::env::temp_dir().join(format!("chat-mcp-registry-{}-{}", std::process::id(), crate::model::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut own = config::Own::default();
        own.servers.insert("stand-in".into(), client::tests::stand_in(&dir));
        own.servers.insert("broken".into(), Transport::Stdio { command: "no-such-mcp-anywhere".into(), args: vec![], env: Default::default() });
        let scope = Scope::at(Places { home: None, own });
        let roots = vec![dir.clone()];
        let servers = scope.servers(&roots);
        assert_eq!(servers.len(), 2);
        settled(&servers, Duration::from_secs(20)).await;
        let stand_in = servers.iter().find(|s| s.spec.name == "stand-in").unwrap().clone();
        let State::Ready { tools, resources, instructions } = stand_in.state() else { panic!("{:?}", stand_in.state()) };
        assert_eq!((tools.len(), resources, instructions.as_deref()), (2, true, Some("Use echo to repeat things.")));
        assert!(matches!(servers.iter().find(|s| s.spec.name == "broken").unwrap().state(), State::Failed(why) if why.contains("wasn't found")));
        // The same project asks again: the same servers, not new ones.
        let again = scope.servers(&roots);
        assert!(again.iter().any(|s| Arc::ptr_eq(s, &stand_in)));
        let said = stand_in.call("echo", json!({"text": "once"})).await.unwrap();
        assert_eq!(client::result_text(&said).lines().next(), Some("echo: once"));
        // Stopped under it, it is started again for the next call.
        *stand_in.conn.lock().await = None;
        let said = stand_in.call("echo", json!({"text": "twice"})).await.unwrap();
        assert_eq!(client::result_text(&said).lines().next(), Some("echo: twice"));
        let read = stand_in.read_resource("memo://today").await.unwrap();
        assert_eq!(read["contents"][0]["text"], "Buy milk.");
        let _ = std::fs::remove_dir_all(dir);
    }
}
