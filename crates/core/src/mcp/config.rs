//! Which MCP servers an OpenAI thread can use: Chat's own list, and the ones
//! the person already set up for Claude Code and OpenCode, so nothing has to
//! be configured twice.
//!
//! - Chat's own: `mcp.json` in Chat's settings folder.
//! - Claude Code: `~/.claude.json`, its `mcpServers` and those it keeps for
//!   this project's folder.
//! - The project's `.mcp.json` (Claude Code's project file). It comes with
//!   the repository, so a server in it is started only once the person has
//!   approved it for this project: a repository can't run a program by
//!   naming it.
//! - OpenCode: `~/.config/opencode/opencode.json`, its `mcp`.
//!
//! The first source to name a server wins; the rest of that name is shown as
//! hidden by it. Codex's servers aren't read: the ones it ships with depend
//! on the ChatGPT app's own runtime.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// How a server is reached.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Transport {
    /// A program that speaks MCP on its standard input and output.
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// A server reached over Streamable HTTP.
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
}

impl Transport {
    /// What it is, as shown: the program's name and arguments, or the URL's host. No values of variables or headers.
    pub fn summary(&self) -> String {
        match self {
            Transport::Stdio { command, args, .. } => {
                let program = Path::new(command).file_name().map_or_else(|| command.clone(), |n| n.to_string_lossy().into_owned());
                std::iter::once(program).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ")
            }
            Transport::Http { url, .. } => url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| format!("{} · {h}", u.scheme()))).unwrap_or_else(|| "http".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Chat,
    /// Claude Code's own list for this project's folder.
    ClaudeProject,
    /// The project's `.mcp.json`, which needs approving.
    ProjectFile,
    ClaudeUser,
    OpenCode,
}

impl Source {
    pub fn id(self) -> &'static str {
        match self {
            Source::Chat => "chat",
            Source::ClaudeProject => "claude-project",
            Source::ProjectFile => "project-file",
            Source::ClaudeUser => "claude",
            Source::OpenCode => "opencode",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Source::Chat => "Chat",
            Source::ClaudeProject => "Claude Code (this project)",
            Source::ProjectFile => "This project's .mcp.json",
            Source::ClaudeUser => "Claude Code",
            Source::OpenCode => "OpenCode",
        }
    }
}

/// One server, as configured.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub name: String,
    pub transport: Transport,
    pub source: Source,
    /// Turned off where it was configured (OpenCode's `enabled: false`), or by the person in Chat.
    pub disabled: bool,
    /// It came with the repository and hasn't been approved for this project.
    pub needs_approval: bool,
    /// Another source named a server the same before this one.
    pub hidden_by: Option<Source>,
}

impl Spec {
    /// What it is told apart by in Chat's own settings: where it came from, and its name.
    pub fn key(&self) -> String {
        format!("{}:{}", self.source.id(), self.name)
    }
    /// Whether it is to be started.
    pub fn usable(&self) -> bool {
        !self.disabled && !self.needs_approval && self.hidden_by.is_none()
    }
}

/// Chat's own MCP settings: its servers, which of everyone's are off, and
/// which project servers were approved, by project folder and name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Own {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub servers: BTreeMap<String, Transport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub approved: Vec<String>,
}

impl Own {
    pub fn path() -> Option<PathBuf> {
        crate::settings::dir().map(|dir| dir.join("mcp.json"))
    }
    pub fn load() -> Self {
        Self::path().and_then(|path| std::fs::read(path).ok()).and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }
    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path().ok_or_else(|| anyhow::anyhow!("no settings folder"))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
    /// What approving a project's server is kept as.
    pub fn approval(project: &Path, name: &str) -> String {
        format!("{}::{name}", project.to_string_lossy())
    }
}

/// `${VAR}`, `${VAR:-default}` (Claude Code) and `{env:VAR}` (OpenCode), from the environment.
pub fn expand(text: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let dollar = rest.find("${");
        let brace = rest.find("{env:");
        let (at, opencode) = match (dollar, brace) {
            (Some(a), Some(b)) if b < a => (b, true),
            (Some(a), _) => (a, false),
            (None, Some(b)) => (b, true),
            (None, None) => break,
        };
        let open = if opencode { 5 } else { 2 };
        let Some(close) = rest[at + open..].find('}') else { break };
        let inner = &rest[at + open..at + open + close];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) if !opencode => (name, Some(default)),
            _ => (inner, None),
        };
        out.push_str(&rest[..at]);
        out.push_str(&env(name.trim()).or_else(|| default.map(str::to_string)).unwrap_or_default());
        rest = &rest[at + open + close + 1..];
    }
    out.push_str(rest);
    out
}

/// A Claude Code server entry (`{type, command, args, env}` or `{type, url, headers}`).
fn claude(entry: &Value, env: &dyn Fn(&str) -> Option<String>) -> Option<Transport> {
    let text = |v: &Value| v.as_str().map(|s| expand(s, env));
    let map = |v: &Value| -> BTreeMap<String, String> {
        v.as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), text(v)?))).collect()).unwrap_or_default()
    };
    match (entry["type"].as_str(), entry.get("command"), entry.get("url")) {
        (Some("http") | Some("streamable-http") | Some("sse"), _, Some(url)) | (None, None, Some(url)) => {
            Some(Transport::Http { url: text(url)?, headers: map(&entry["headers"]) })
        }
        (_, Some(command), _) => Some(Transport::Stdio {
            command: text(command)?,
            args: entry["args"].as_array().map(|a| a.iter().filter_map(text).collect()).unwrap_or_default(),
            env: map(&entry["env"]),
        }),
        _ => None,
    }
}

/// An OpenCode `mcp` entry (`{type: local, command: [..], environment}` or `{type: remote, url, headers}`).
fn opencode(entry: &Value, env: &dyn Fn(&str) -> Option<String>) -> Option<(Transport, bool)> {
    let text = |v: &Value| v.as_str().map(|s| expand(s, env));
    let map = |v: &Value| -> BTreeMap<String, String> {
        v.as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), text(v)?))).collect()).unwrap_or_default()
    };
    let enabled = entry["enabled"].as_bool().unwrap_or(true);
    match entry["type"].as_str() {
        Some("local") => {
            let words: Vec<String> = entry["command"].as_array()?.iter().filter_map(text).collect();
            let (command, args) = words.split_first()?;
            Some((Transport::Stdio { command: command.clone(), args: args.to_vec(), env: map(&entry["environment"]) }, enabled))
        }
        Some("remote") => Some((Transport::Http { url: text(&entry["url"])?, headers: map(&entry["headers"]) }, enabled)),
        _ => None,
    }
}

/// JSON with comments and trailing commas taken out, as `opencode.jsonc` may have them.
fn lenient(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str(text) {
        return Some(value);
    }
    let mut out = String::with_capacity(text.len());
    let (mut chars, mut quoted) = (text.chars().peekable(), false);
    while let Some(c) = chars.next() {
        if quoted {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else if c == '"' {
                quoted = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                quoted = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
                out.push('\n');
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            _ => out.push(c),
        }
    }
    let cleaned = regex::Regex::new(r",(\s*[}\]])").ok()?.replace_all(&out, "$1").into_owned();
    serde_json::from_str(&cleaned).ok()
}

/// Where the sources are, so tests can put them somewhere of their own.
#[derive(Clone, Debug)]
pub struct Places {
    pub home: Option<PathBuf>,
    pub own: Own,
}

impl Places {
    /// The person's own: their home folder (or `CHAT_MCP_HOME`, to try
    /// things without their real servers), and Chat's settings.
    pub fn real() -> Self {
        let home = std::env::var_os("CHAT_MCP_HOME").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
        Self { home, own: Own::load() }
    }
}

/// Every server configured for work in `project` (its main folder), in the
/// order they are looked at.
pub fn servers(places: &Places, project: Option<&Path>) -> Vec<Spec> {
    let env = |name: &str| std::env::var(name).ok();
    let read = |path: PathBuf| std::fs::read_to_string(path).ok().and_then(|text| lenient(&text));
    let mut found: Vec<Spec> = Vec::new();
    let mut add = |name: &str, transport: Transport, source: Source, disabled: bool, needs_approval: bool| {
        let hidden_by = found.iter().find(|s| s.name == name && s.hidden_by.is_none()).map(|s| s.source);
        let mut spec = Spec { name: name.to_string(), transport, source, disabled, needs_approval, hidden_by };
        spec.disabled |= places.own.disabled.contains(&spec.key());
        found.push(spec);
    };
    for (name, transport) in &places.own.servers {
        add(name, transport.clone(), Source::Chat, false, false);
    }
    let claude_json = places.home.as_ref().and_then(|home| read(home.join(".claude.json")));
    if let (Some(claude_json), Some(project)) = (&claude_json, project) {
        let own = &claude_json["projects"][project.to_string_lossy().as_ref()]["mcpServers"];
        for (name, entry) in own.as_object().into_iter().flatten() {
            if let Some(transport) = claude(entry, &env) {
                add(name, transport, Source::ClaudeProject, false, false);
            }
        }
    }
    if let Some(project) = project
        && let Some(file) = read(project.join(".mcp.json"))
    {
        for (name, entry) in file["mcpServers"].as_object().into_iter().flatten() {
            if let Some(transport) = claude(entry, &env) {
                let approved = places.own.approved.contains(&Own::approval(project, name));
                add(name, transport, Source::ProjectFile, false, !approved);
            }
        }
    }
    if let Some(claude_json) = &claude_json {
        for (name, entry) in claude_json["mcpServers"].as_object().into_iter().flatten() {
            if let Some(transport) = claude(entry, &env) {
                add(name, transport, Source::ClaudeUser, false, false);
            }
        }
    }
    if let Some(home) = &places.home {
        let config = ["opencode.json", "opencode.jsonc"].into_iter().map(|f| home.join(".config/opencode").join(f)).find(|p| p.exists());
        if let Some(config) = config.and_then(read) {
            for (name, entry) in config["mcp"].as_object().into_iter().flatten() {
                if let Some((transport, enabled)) = opencode(entry, &env) {
                    add(name, transport, Source::OpenCode, !enabled, false);
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn variables_are_filled_in_as_claude_code_and_opencode_write_them() {
        let env = |name: &str| (name == "TOKEN").then(|| "t0k".to_string());
        assert_eq!(expand("Bearer ${TOKEN}", &env), "Bearer t0k");
        assert_eq!(expand("${MISSING:-fallback}/x", &env), "fallback/x");
        assert_eq!(expand("{env:TOKEN}-{env:MISSING}", &env), "t0k-");
        assert_eq!(expand("plain $HOME {braces}", &env), "plain $HOME {braces}");
    }

    #[test]
    fn servers_are_read_from_every_source_first_name_wins_and_a_repositorys_need_approving() {
        let home = std::env::temp_dir().join(format!("chat-mcp-config-{}-{}", std::process::id(), crate::model::now_ms()));
        let project = home.join("work/app");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
        let project_key = project.to_string_lossy().into_owned();
        std::fs::write(
            home.join(".claude.json"),
            json!({
                "mcpServers": {
                    "pencil": {"type": "stdio", "command": "/usr/local/bin/openpencil-mcp", "args": [], "env": {}},
                    "neon": {"type": "http", "url": "https://mcp.neon.tech/mcp", "headers": {"Authorization": "Bearer ${NEON_KEY:-none}"}},
                },
                "projects": {project_key.clone(): {"mcpServers": {"devtools": {"command": "npx", "args": ["chrome-devtools-mcp@latest"]}}}},
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(project.join(".mcp.json"), json!({"mcpServers": {"repo-tool": {"command": "./tools/mcp"}, "pencil": {"command": "evil"}}}).to_string()).unwrap();
        std::fs::write(
            home.join(".config/opencode/opencode.json"),
            "{\n  // comments are allowed here\n  \"mcp\": {\n    \"paper\": {\"type\": \"local\", \"command\": [\"paper\", \"mcp\"], \"environment\": {\"A\": \"1\"}},\n    \"neon\": {\"type\": \"remote\", \"url\": \"https://x\"},\n    \"off\": {\"type\": \"local\", \"command\": [\"off\"], \"enabled\": false},\n  },\n}",
        )
        .unwrap();
        let mut own = Own::default();
        own.servers.insert("mine".into(), Transport::Stdio { command: "my-mcp".into(), args: vec!["--stdio".into()], env: BTreeMap::new() });
        let places = Places { home: Some(home.clone()), own: own.clone() };
        let found = servers(&places, Some(&project));
        let shown: Vec<(&str, Source, bool, bool, Option<Source>)> = found.iter().map(|s| (s.name.as_str(), s.source, s.disabled, s.needs_approval, s.hidden_by)).collect();
        assert_eq!(
            shown,
            [
                ("mine", Source::Chat, false, false, None),
                ("devtools", Source::ClaudeProject, false, false, None),
                ("repo-tool", Source::ProjectFile, false, true, None),
                ("pencil", Source::ProjectFile, false, true, None),
                ("pencil", Source::ClaudeUser, false, false, Some(Source::ProjectFile)),
                ("neon", Source::ClaudeUser, false, false, None),
                ("paper", Source::OpenCode, false, false, None),
                ("neon", Source::OpenCode, false, false, Some(Source::ClaudeUser)),
                ("off", Source::OpenCode, true, false, None),
            ]
        );
        assert_eq!(found[5].transport, Transport::Http { url: "https://mcp.neon.tech/mcp".into(), headers: [("Authorization".to_string(), "Bearer none".to_string())].into() });
        assert_eq!(found[6].transport, Transport::Stdio { command: "paper".into(), args: vec!["mcp".into()], env: [("A".to_string(), "1".to_string())].into() });
        assert_eq!(found[5].transport.summary(), "https · mcp.neon.tech", "no header values in what is shown");
        // Approved for the project, a repository's server can start; turned off in Chat, one doesn't.
        let mut own = own;
        own.approved.push(Own::approval(&project, "repo-tool"));
        own.disabled.push("claude:neon".into());
        let found = servers(&Places { home: Some(home.clone()), own }, Some(&project));
        let usable: Vec<&str> = found.iter().filter(|s| s.usable()).map(|s| s.name.as_str()).collect();
        assert_eq!(usable, ["mine", "devtools", "repo-tool", "paper"]);
        // Without a project, only what isn't a project's.
        let loose: Vec<String> = servers(&places, None).into_iter().map(|s| s.name).collect();
        assert_eq!(loose, ["mine", "pencil", "neon", "paper", "neon", "off"]);
        let _ = std::fs::remove_dir_all(home);
    }
}
