//! Searching the web for the model: `websearch`, as OpenCode does it with
//! no account of its own: through Exa's public search endpoint, which needs
//! no key (an `EXA_API_KEY` in Chat's environment is used when there is
//! one). The first search asks the person whether to allow web search at
//! all; the answer is kept with the permissions, and "off" takes the tool
//! away. Only the query is sent: nothing of the project or the thread.
use super::{Access, Action, Checked, Output, Stage, Status, clip, permission::Request};
use crate::agent::{Kind, Pick, Question, QuestionKind, Reply};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

/// Exa's search endpoint, an MCP server spoken to one call at a time.
const ENDPOINT: &str = "https://mcp.exa.ai/mcp";
const TOOL: &str = "web_search_exa";
const RESULTS: u64 = 8;
const RESPONSE_BYTES: usize = 256 * 1024;
const SECS: u64 = 25;
/// The most of each result's text that goes back, and of a query.
const RESULT_CHARS: usize = 4_000;
const QUERY_CHARS: usize = 400;
pub const NO_RESULTS: &str = "No search results found. Please try a different query.";

/// Where searches go: Exa, unless a test has put a stand-in there.
fn endpoint() -> String {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(endpoint) = testing::ENDPOINT.get() {
        return endpoint.clone();
    }
    let mut url = ENDPOINT.to_string();
    if let Ok(key) = std::env::var("EXA_API_KEY")
        && !key.trim().is_empty()
    {
        url = format!("{url}?exaApiKey={}", url::form_urlencoded::byte_serialize(key.trim().as_bytes()).collect::<String>());
    }
    url
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Args {
    query: String,
}

pub(super) fn check(args: Args) -> Result<Checked, Output> {
    let query = args.query.split_whitespace().collect::<Vec<_>>().join(" ");
    if query.is_empty() {
        return Err(Output::error("Say what to search for."));
    }
    if query.chars().count() > QUERY_CHARS {
        return Err(Output::error(format!("A search is at most {QUERY_CHARS} characters. Search for something shorter.")));
    }
    let title = format!("Search the web: {}", clip(&query, 80));
    // As in OpenCode, "Allow always" allows every search.
    let requests = vec![Request::new("websearch", vec![query.clone()]).saving(vec!["*".into()])];
    Ok(Checked::new(title, Kind::Fetch, Access::Read, Vec::new(), requests, Stage::Ready { diffs: Vec::new(), action: Action::Search(query) }))
}

/// The question put before the first search: whether there is to be web search at all.
pub fn consent() -> Question {
    Question {
        field: "choice".into(),
        title: Some("Web Search".into()),
        prompt: Some("Allow Chat to search the web for up-to-date information? Searches go to Exa; only the search itself is sent.".into()),
        kind: QuestionKind::Single(vec![
            Pick { value: "allow".into(), label: "Allow search via Exa".into(), description: None },
            Pick { value: "disable".into(), label: "Disable web search".into(), description: Some("Change this later in Settings → Permissions.".into()) },
        ]),
        required: true,
    }
}

/// What the person said to [`consent`]: `Some(true)` to allow, `Some(false)` to turn it off, `None` for no answer.
pub fn consented(replies: Option<&[(String, Reply)]>) -> Option<bool> {
    let replies = replies?;
    match replies.iter().find(|(field, _)| field == "choice").map(|(_, reply)| reply) {
        Some(Reply::Text(choice)) => Some(choice == "allow"),
        Some(Reply::Picks(picks)) => picks.first().map(|p| p == "allow"),
        _ => None,
    }
}

/// What a refused or turned-off search tells the model.
pub fn off() -> Output {
    Output::failed(Status::Denied, "Web search is turned off. Don't try to search another way; say what you'd have looked up. The user can turn it on in Settings → Permissions.")
}

/// Search, and say what was found: each result's address, title, date and text.
pub(super) async fn run(query: &str, cancel: &super::Cancel) -> Output {
    tokio::select! {
        _ = cancel.cancelled() => Output::failed(Status::Cancelled, "Stopped."),
        output = search(query) => output,
    }
}

async fn search(query: &str) -> Output {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(SECS))
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .user_agent(concat!("Chat/", env!("CARGO_PKG_VERSION"), " (websearch)"))
        .build();
    let Ok(client) = client else { return Output::error("Chat couldn't make a web request.") };
    let call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": TOOL, "arguments": { "query": query, "numResults": RESULTS } },
    });
    let response = match client.post(endpoint()).header("Accept", "application/json, text/event-stream").json(&call).send().await {
        Ok(response) => response,
        Err(e) => return Output::error(format!("The search couldn't be made: {}.", crate::chatgpt::network_error(e))),
    };
    let status = response.status();
    if !status.is_success() {
        let said = match status.as_u16() {
            429 => "Exa is limiting searches just now (HTTP 429). Try again in a while.".to_string(),
            401 | 403 => format!("Exa refused the search (HTTP {}). If EXA_API_KEY is set, check it.", status.as_u16()),
            code => format!("The search failed (HTTP {code})."),
        };
        return Output::error(said);
    }
    let body = crate::chatgpt::read_bounded(response, RESPONSE_BYTES).await;
    let result = match answer(&String::from_utf8_lossy(&body)) {
        Some(Ok(result)) => result,
        Some(Err(why)) => return Output::error(format!("The search failed: {why}")),
        None => return Output::error("The search service's answer couldn't be read."),
    };
    let text = result["content"].as_array().into_iter().flatten().filter_map(|item| item["text"].as_str()).collect::<Vec<_>>().join("\n");
    if result["isError"] == json!(true) {
        return Output::error(format!("The search failed: {}", if text.trim().is_empty() { "the service said it couldn't" } else { text.trim() }));
    }
    let found = results(&text);
    if found.is_empty() {
        return Output::ok(json!({ "query": query, "results": [], "message": NO_RESULTS })).with_shown("No results");
    }
    let shown = found.iter().map(|r| format!("{} — {}", r["title"].as_str().unwrap_or("(untitled)"), r["url"].as_str().unwrap_or_default())).collect::<Vec<_>>().join("\n");
    Output::ok(json!({ "query": query, "results": found })).with_shown(shown)
}

/// The answer to the call, from a plain JSON reply or an event stream: a
/// server may send notifications first, so only a message with an id and no
/// method counts.
fn answer(body: &str) -> Option<Result<Value, String>> {
    let parse = |payload: &str| -> Option<Result<Value, String>> {
        let message: Value = serde_json::from_str(payload.trim()).ok()?;
        if message.get("id").is_none() || message.get("method").is_some() {
            return None;
        }
        if let Some(error) = message.get("error") {
            return Some(Err(error["message"].as_str().unwrap_or("the request failed").to_string()));
        }
        message.get("result").cloned().map(Ok)
    };
    if body.trim_start().starts_with('{') {
        return parse(body);
    }
    // Server-sent events: each event's `data:` lines, joined.
    body.replace("\r\n", "\n").split("\n\n").find_map(|event| {
        let data = event.lines().filter_map(|line| line.strip_prefix("data:")).map(|d| d.strip_prefix(' ').unwrap_or(d)).collect::<Vec<_>>().join("\n");
        (!data.is_empty()).then(|| parse(&data)).flatten()
    })
}

/// Exa's results, which come as blocks of `Title:`, `URL:`, `Published:`
/// and then the page's highlights or text, divided by `---` lines.
fn results(text: &str) -> Vec<Value> {
    let field = |block: &str, name: &str| {
        block.lines().find_map(|line| line.strip_prefix(name).and_then(|rest| rest.strip_prefix(':'))).map(str::trim).filter(|v| !v.is_empty() && *v != "N/A").map(str::to_string)
    };
    text.replace("\r\n", "\n")
        .split("\n\n---\n\n")
        .filter_map(|block| {
            let url = field(block, "URL")?;
            let mut result = json!({ "url": url });
            if let Some(title) = field(block, "Title") {
                result["title"] = json!(title);
            }
            if let Some(published) = field(block, "Published") {
                result["published"] = json!(published);
            }
            let content = block.lines().position(|line| line.starts_with("Highlights:") || line.starts_with("Text:")).map(|at| {
                let lines: Vec<&str> = block.lines().collect();
                let first = lines[at].split_once(':').map_or("", |(_, rest)| rest.trim());
                std::iter::once(first).chain(lines[at + 1..].iter().copied()).collect::<Vec<_>>().join("\n").trim().to_string()
            });
            if let Some(content) = content.filter(|c| !c.is_empty()) {
                result["content"] = json!(clip(&content, RESULT_CHARS));
            }
            Some(result)
        })
        .collect()
}

#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use std::sync::OnceLock;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub(super) static ENDPOINT: OnceLock<String> = OnceLock::new();

    /// Point searches at a stand-in for Exa on this machine, for every test in
    /// the process. It answers by the query: `nothing` finds nothing, `quota`
    /// is a tool error, `json` answers in plain JSON, and anything else finds
    /// two pages, sent as an event stream after a notification.
    pub fn stand_in() {
        ENDPOINT.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime.block_on(async move {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    tx.send(format!("http://{}/mcp", listener.local_addr().unwrap())).unwrap();
                    loop {
                        let Ok((mut socket, _)) = listener.accept().await else { continue };
                        tokio::spawn(async move {
                            let mut read = Vec::new();
                            let mut buffer = [0_u8; 4096];
                            let body = loop {
                                let Ok(n) = socket.read(&mut buffer).await else { return };
                                if n == 0 {
                                    return;
                                }
                                read.extend_from_slice(&buffer[..n]);
                                let text = String::from_utf8_lossy(&read).to_string();
                                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                                    let length = head
                                        .lines()
                                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                        .unwrap_or(0);
                                    if body.len() >= length {
                                        break body.to_string();
                                    }
                                }
                            };
                            let call: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                            let query = call["params"]["arguments"]["query"].as_str().unwrap_or_default().to_string();
                            let pages = "Title: Rust 1.99 released\nURL: https://blog.rust-lang.org/1.99\nPublished: 2026-12-01T00:00:00.000Z\nAuthor: N/A\nHighlights:\nRust 1.99 brings\nnew things.\n\n---\n\nTitle: N/A\nURL: https://example.com/notes\nPublished: N/A\nText: Notes on the release.";
                            let result = match query.as_str() {
                                "nothing" => serde_json::json!({ "content": [{ "type": "text", "text": "" }] }),
                                "quota" => serde_json::json!({ "isError": true, "content": [{ "type": "text", "text": "Free quota exhausted." }] }),
                                _ => serde_json::json!({ "content": [{ "type": "text", "text": pages }] }),
                            };
                            let answer = serde_json::json!({ "jsonrpc": "2.0", "id": call["id"], "result": result });
                            let (kind, body) = if query == "json" {
                                ("application/json", answer.to_string())
                            } else {
                                let note = serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/message", "params": {} });
                                ("text/event-stream", format!("event: message\ndata: {note}\n\nevent: message\ndata: {answer}\n\n"))
                            };
                            let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                            let _ = socket.write_all(reply.as_bytes()).await;
                            let _ = socket.shutdown().await;
                        });
                    }
                });
            });
            rx.recv().unwrap()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exas_results_read_as_addresses_titles_dates_and_text() {
        let text = "Title: A\nURL: https://a.example\nPublished: 2026-01-02T00:00:00.000Z\nHighlights:\nfirst\nsecond\n\n---\n\nTitle: N/A\nURL: https://b.example\nPublished: N/A\nText: body\n\n---\n\nno address here";
        assert_eq!(
            results(text),
            vec![
                json!({ "url": "https://a.example", "title": "A", "published": "2026-01-02T00:00:00.000Z", "content": "first\nsecond" }),
                json!({ "url": "https://b.example", "content": "body" }),
            ]
        );
    }

    #[test]
    fn the_answer_is_found_in_json_or_an_event_stream() {
        assert_eq!(answer(r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#), Some(Ok(json!({"a": 1}))));
        let stream = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"message\":\"bad\"}}";
        assert_eq!(answer(stream), Some(Err("bad".into())));
        assert_eq!(answer("nothing"), None);
    }

    #[tokio::test]
    async fn a_search_returns_real_links_and_says_when_it_finds_nothing_or_fails() {
        testing::stand_in();
        let cancel = super::super::Cancel::default();
        for query in ["rust release", "json"] {
            let found = run(query, &cancel).await;
            assert_eq!(found.status, Status::Ok, "{}", found.model);
            let body: Value = serde_json::from_str(&found.model).unwrap();
            assert_eq!(body["results"][0]["url"], "https://blog.rust-lang.org/1.99");
            assert_eq!(body["results"][0]["content"], "Rust 1.99 brings\nnew things.");
            assert_eq!(body["results"][1], json!({ "url": "https://example.com/notes", "content": "Notes on the release." }));
            assert!(found.shown.unwrap().contains("Rust 1.99 released — https://blog.rust-lang.org/1.99"));
        }
        let none = run("nothing", &cancel).await;
        assert!(none.model.contains(NO_RESULTS));
        let failed = run("quota", &cancel).await;
        assert!(failed.status == Status::Error && failed.model.contains("Free quota exhausted"), "{}", failed.model);
    }

    #[test]
    fn a_search_is_checked_by_its_query_and_always_allows_every_search() {
        let checked = check(Args { query: "  latest   tokio\nrelease ".into() }).unwrap();
        assert_eq!(checked.requests[0].resources, ["latest tokio release"]);
        assert_eq!(checked.requests[0].save, ["*"]);
        assert!(check(Args { query: "  ".into() }).is_err());
        assert!(check(Args { query: "x".repeat(QUERY_CHARS + 1) }).is_err());
    }

    #[test]
    fn the_consent_answer_is_read_from_the_form() {
        assert_eq!(consented(Some(&[("choice".into(), Reply::Text("allow".into()))])), Some(true));
        assert_eq!(consented(Some(&[("choice".into(), Reply::Text("disable".into()))])), Some(false));
        assert_eq!(consented(None), None);
    }
}
