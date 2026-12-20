//! The two requests a signed-in account makes, both with its access token and
//! nothing else: the models it may use, and a streamed reply.
//!
//! The plan-usage route is a preview with a narrow contract. A reply is asked
//! for with `store: false`, `stream: true` and the whole conversation in
//! `input`, and with none of the Responses API's other knobs.
use super::{Endpoints, network_error, read_bounded};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, time::Duration};

/// How long response headers are waited for.
const HEADERS_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a stream may say nothing before it counts as lost. Reset by
/// anything that arrives, so a long reply is never cut for being long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// The first wait before trying the catalog again; each one after is longer.
const BACKOFF: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 600 });

/// A model the account may use, as the catalog names it.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// What a request names it by.
    pub slug: String,
    /// What the picker shows.
    pub name: String,
    /// Its context window in tokens, when the catalog says.
    pub context: Option<u64>,
    /// How hard it can be asked to think, as far as the catalog says.
    pub efforts: Efforts,
    /// The level it thinks at when a request names none, when the catalog says.
    pub default_effort: Option<String>,
}

/// One level of reasoning effort a model takes, by the id a request names it by.
#[derive(Clone, Debug, PartialEq)]
pub struct Effort {
    pub id: String,
    pub description: Option<String>,
}

/// What the catalog says of a model's reasoning effort. Saying nothing is
/// not the same as saying none: levels are never assumed for a model the
/// catalog didn't list them for.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Efforts {
    /// The catalog didn't say. Nothing is offered, and nothing is sent.
    #[default]
    Unknown,
    /// The levels it takes, in the catalog's order. Empty when it takes none.
    Listed(Vec<Effort>),
}

impl Efforts {
    /// Read `supported_reasoning_levels`: objects with an `effort` and
    /// perhaps a `description`. Each id once, in the order given.
    fn read(levels: &serde_json::Value) -> Self {
        let Some(levels) = levels.as_array() else { return Self::Unknown };
        let mut listed: Vec<Effort> = Vec::new();
        for level in levels {
            let Some(id) = level["effort"].as_str().or(level.as_str()).map(str::trim).filter(|id| !id.is_empty()) else { continue };
            if listed.iter().any(|known| known.id == id) {
                continue;
            }
            let description = level["description"].as_str().map(str::trim).filter(|d| !d.is_empty()).map(str::to_string);
            listed.push(Effort { id: id.to_string(), description });
        }
        Self::Listed(listed)
    }

    /// The levels there are to choose between: none unless there are at
    /// least two, since one level is no choice.
    pub fn choices(&self) -> &[Effort] {
        match self {
            Self::Listed(levels) if levels.len() > 1 => levels,
            _ => &[],
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.choices().iter().any(|level| level.id == id)
    }
}

impl Model {
    /// A model of which only its name and window are known.
    pub fn plain(slug: &str, name: &str, context: Option<u64>) -> Self {
        Self { slug: slug.into(), name: name.into(), context, efforts: Efforts::Unknown, default_effort: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speaker {
    User,
    Assistant,
}

/// One thing in a conversation, as it is kept to be sent again: OpenAI
/// stores none of it. Kept as JSON, one item a row; a row written before
/// there were tools is a plain message and still reads as one.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A message as plain text: everything the person says, and what the
    /// model says in a conversation without tools.
    Text { role: Speaker, content: String },
    /// Something the model put out in a reply that had tools on offer, kept
    /// as it came so it can go back as it was: a message with its phase, a
    /// function call, or reasoning sealed so only OpenAI can read it.
    Output(serde_json::Value),
    /// What a function call came to, under the call's own id.
    Result { call_id: String, output: String },
    /// Written down before a call that changes something starts, and never
    /// sent. A call with one of these and no result may or may not have
    /// happened: the app closed in between.
    Intent { call_id: String },
}

/// A function call the model made.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// What its result goes back under: the call's id, not the output item's.
    pub id: String,
    pub name: String,
    pub namespace: Option<String>,
    /// Its arguments, as the JSON text the model wrote.
    pub arguments: String,
}

impl Item {
    pub fn user(content: impl Into<String>) -> Self {
        Self::Text { role: Speaker::User, content: content.into() }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::Text { role: Speaker::Assistant, content: content.into() }
    }
    pub fn result(call_id: impl Into<String>, output: impl Into<String>) -> Self {
        Self::Result { call_id: call_id.into(), output: output.into() }
    }

    /// The function call this is, if it is one.
    pub fn call(&self) -> Option<Call> {
        let Self::Output(item) = self else { return None };
        if item["type"] != "function_call" {
            return None;
        }
        let text = |field: &str| item[field].as_str().map(str::to_string);
        Some(Call { id: text("call_id")?, name: text("name")?, namespace: text("namespace"), arguments: text("arguments").unwrap_or_default() })
    }

    /// What it says, if it is a message.
    pub fn said(&self) -> Option<(Speaker, String)> {
        match self {
            Self::Text { role, content } => Some((*role, content.clone())),
            Self::Output(item) if item["type"] == "message" => {
                let parts = item["content"].as_array()?;
                let text: String = parts.iter().filter_map(|p| p["text"].as_str().or(p["refusal"].as_str())).collect();
                (!text.is_empty()).then_some((Speaker::Assistant, text))
            }
            _ => None,
        }
    }

    fn reasoning(&self) -> bool {
        matches!(self, Self::Output(item) if item["type"] == "reasoning")
    }

    /// As it is kept.
    fn stored(&self) -> serde_json::Value {
        match self {
            Self::Text { role, content } => serde_json::json!({ "role": role, "content": content }),
            Self::Output(item) => item.clone(),
            Self::Result { call_id, output } => serde_json::json!({ "type": "function_call_output", "call_id": call_id, "output": output }),
            Self::Intent { call_id } => serde_json::json!({ "type": "chat.intent", "call_id": call_id }),
        }
    }

    /// Read back what was kept. A row with no `type` is a message from
    /// before there were tools.
    fn read(value: serde_json::Value) -> Result<Self, String> {
        let text = |field: &str| value[field].as_str().map(str::to_string).ok_or_else(|| format!("a kept item has no {field}"));
        match value["type"].as_str() {
            None => {
                let role = serde_json::from_value(value["role"].clone()).map_err(|_| "a kept message has no speaker".to_string())?;
                Ok(Self::Text { role, content: text("content")? })
            }
            Some("function_call_output") => Ok(Self::Result { call_id: text("call_id")?, output: text("output")? }),
            Some("chat.intent") => Ok(Self::Intent { call_id: text("call_id")? }),
            Some(_) => Ok(Self::Output(value)),
        }
    }
}

impl Serialize for Item {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.stored().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Item {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::read(serde_json::Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// An item of a finished reply, cut down to what may be sent back. Ids go:
/// with nothing stored at OpenAI, an id would point at nothing. Reasoning
/// is kept only sealed, never as text, and anything this build didn't ask
/// for (a hosted tool's record, say) isn't kept at all.
fn kept(item: &serde_json::Value) -> Option<serde_json::Value> {
    use serde_json::json;
    match item["type"].as_str()? {
        "message" => {
            let parts: Vec<serde_json::Value> = item["content"]
                .as_array()?
                .iter()
                .filter_map(|part| match part["type"].as_str()? {
                    "output_text" => Some(json!({ "type": "output_text", "text": part["text"].as_str()? })),
                    "refusal" => Some(json!({ "type": "refusal", "refusal": part["refusal"].as_str()? })),
                    _ => None,
                })
                .collect();
            if parts.is_empty() {
                return None;
            }
            let mut message = json!({ "type": "message", "role": "assistant", "content": parts });
            if let Some(phase) = item["phase"].as_str() {
                message["phase"] = json!(phase);
            }
            Some(message)
        }
        "reasoning" => {
            let sealed = item["encrypted_content"].as_str()?;
            Some(json!({ "type": "reasoning", "summary": [], "encrypted_content": sealed }))
        }
        "function_call" => {
            let mut call = json!({ "type": "function_call", "call_id": item["call_id"].as_str()?, "name": item["name"].as_str()?, "arguments": item["arguments"].as_str().unwrap_or("{}") });
            if let Some(namespace) = item["namespace"].as_str() {
                call["namespace"] = json!(namespace);
            }
            Some(call)
        }
        _ => None,
    }
}

/// What went wrong with a request, sorted by what there is to do about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The token wasn't accepted; one that went stale early can be renewed once.
    Unauthorized,
    /// The sign-in itself wasn't accepted for plan use.
    InvalidUser,
    /// Plan use isn't open to this person, workspace or place.
    NotEligible,
    /// The registration or what it was granted doesn't cover this.
    Grant,
    /// Not a request the plan route serves.
    Route,
    /// The request asked for something the plan route doesn't do.
    Unsupported,
    /// The plan's allowance is used up.
    UsageLimit,
    /// The conversation no longer fits the model.
    TooLong,
    /// Trouble at OpenAI's end; the sign-in is fine.
    Unavailable,
    /// The request never arrived, or the reply stopped arriving.
    Network,
    Other,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApiError {
    pub status: Option<u16>,
    pub code: Option<String>,
    /// Which part of the request the error is about.
    pub param: Option<String>,
    /// OpenAI's own words, cut short. For reading, not for deciding by.
    pub detail: Option<String>,
    /// Kept so a failure can be reported to OpenAI.
    pub request_id: Option<String>,
    /// Seconds OpenAI asked to be left alone for.
    pub retry_after: Option<u64>,
    /// A failure of the connection rather than an answer.
    pub network: bool,
}

/// One line of at most `max` characters: an error's text is shown, not trusted.
fn clip(text: &str, max: usize) -> Option<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = line.chars().take(max).collect();
    (!cut.is_empty()).then(|| if cut.len() < line.len() { format!("{cut}…") } else { cut })
}

impl ApiError {
    fn network(why: String) -> Self {
        Self { detail: Some(why), network: true, ..Default::default() }
    }

    /// Read an error object: `{code, message, param}`, or just its text.
    fn from_value(error: &serde_json::Value) -> Self {
        let text = |field: &str| error[field].as_str().and_then(|t| clip(t, 80));
        Self {
            code: text("code").or_else(|| text("type").filter(|t| t != "error")),
            param: text("param"),
            detail: error["message"].as_str().or_else(|| error.as_str()).and_then(|t| clip(t, 300)),
            ..Default::default()
        }
    }

    /// Read a response that isn't a success, before anything treats it as a stream.
    async fn from_response(response: reqwest::Response) -> Self {
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let request_id = header("x-request-id").and_then(|id| clip(&id, 80));
        let retry_after = header("retry-after").and_then(|s| s.trim().parse().ok());
        let body: serde_json::Value = serde_json::from_slice(&read_bounded(response, 64 * 1024).await).unwrap_or_default();
        // Admission errors come as `{"detail": …}` rather than an error object.
        let mut error = if body["error"].is_null() { Self::from_value(&body["detail"]) } else { Self::from_value(&body["error"]) };
        error.status = Some(status);
        error.request_id = request_id;
        error.retry_after = retry_after;
        error
    }

    pub fn problem(&self) -> Problem {
        match self.code.as_deref().unwrap_or_default() {
            "subscription_sharing_invalid_user" => Problem::InvalidUser,
            "subscription_sharing_user_not_eligible" => Problem::NotEligible,
            "chatpass_v2_scope_not_authorized" | "chatpass_v2_invalid_authorization_context" => Problem::Grant,
            "subscription_sharing_route_not_supported" => Problem::Route,
            "subscription_sharing_unsupported_capability" => Problem::Unsupported,
            "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => Problem::Unavailable,
            "context_length_exceeded" => Problem::TooLong,
            code if code.ends_with("usage_limit_exceeded") => Problem::UsageLimit,
            _ if self.network => Problem::Network,
            _ => match self.status {
                Some(401) => Problem::Unauthorized,
                Some(403) => Problem::NotEligible,
                Some(429 | 500..=599) => Problem::Unavailable,
                _ => Problem::Other,
            },
        }
    }

    /// Worth asking again shortly, for a request that changes nothing.
    fn passing(&self) -> bool {
        matches!(self.problem(), Problem::Unavailable | Problem::Network)
    }

    /// What to tell the person: what happened and what they can do. Never a
    /// token, a URL with parameters, or the request.
    pub fn text(&self) -> String {
        let said = self.detail.as_deref().map(|d| format!(" OpenAI says: {d}")).unwrap_or_default();
        let code = self.code.as_deref().map(|c| format!(" ({c})")).unwrap_or_default();
        let mut text = match self.problem() {
            Problem::UsageLimit => format!(
                "You've reached your ChatGPT plan's usage limit, so plan requests are paused. Nothing was sent any other way or charged elsewhere. \
                 See what's left and when it resets: {}{said}",
                super::USAGE_URL
            ),
            Problem::NotEligible => {
                format!("ChatGPT plan usage isn't available for this account, workspace or region{code}. Signing in again won't change that.{said}")
            }
            Problem::Unavailable => {
                format!("ChatGPT plan usage is temporarily unavailable{code}. Your sign-in is kept: send your message again in a moment.{said}")
            }
            Problem::InvalidUser | Problem::Unauthorized => format!(
                "OpenAI didn't accept this ChatGPT sign-in for the request{code}. Check which account is in use in Settings → OpenAI, \
                 and reconnect it if this keeps happening.{said}"
            ),
            Problem::Grant => format!("This ChatGPT connection isn't authorized for plan usage{code}. Reconnect the account in Settings → OpenAI.{said}"),
            Problem::Route => format!("OpenAI doesn't serve this kind of request on a ChatGPT plan{code}.{said}"),
            Problem::Unsupported => format!(
                "The request used something a ChatGPT plan doesn't support here{}{code}.{said}",
                self.param.as_deref().map(|p| format!(": {p}")).unwrap_or_default()
            ),
            Problem::TooLong => "This thread has grown too long for the model. Start a new thread, or hand this one off to carry a summary over.".to_string(),
            Problem::Network => format!("Couldn't reach OpenAI: {}.", self.detail.as_deref().unwrap_or("the connection failed")),
            Problem::Other => match self.status {
                Some(status) => format!("OpenAI returned an error (HTTP {status}){code}.{said}"),
                None => format!("OpenAI reported an error{code}.{said}"),
            },
        };
        if let Some(id) = &self.request_id {
            text.push_str(&format!(" Request ID: {id}."));
        }
        text
    }
}

/// The models the account may be shown, in the server's order. The catalog
/// is the only word on what an account can use: nothing is assumed from a
/// list kept in the app.
pub async fn models(http: &reqwest::Client, endpoints: &Endpoints, access: &str) -> Result<Vec<Model>, ApiError> {
    let mut wait = BACKOFF;
    for attempt in 0.. {
        match models_once(http, endpoints, access).await {
            // Only reading, so a passing failure is worth a few more tries.
            Err(error) if error.passing() && attempt < 2 => {
                let asked = error.retry_after.map(Duration::from_secs).unwrap_or(wait);
                tokio::time::sleep(asked.min(Duration::from_secs(5))).await;
                wait *= 3;
            }
            result => return result,
        }
    }
    unreachable!()
}

async fn models_once(http: &reqwest::Client, endpoints: &Endpoints, access: &str) -> Result<Vec<Model>, ApiError> {
    let sent = http.get(&endpoints.models).bearer_auth(access).header("Accept", "application/json").timeout(Duration::from_secs(20)).send().await;
    let response = sent.map_err(|e| ApiError::network(network_error(e)))?;
    if !response.status().is_success() {
        return Err(ApiError::from_response(response).await);
    }
    let body: serde_json::Value = serde_json::from_slice(&read_bounded(response, 4 * 1024 * 1024).await).unwrap_or_default();
    // `models`, where the API-key catalog has `data`.
    let Some(listed) = body["models"].as_array() else {
        return Err(ApiError { detail: Some("the model list couldn't be read".into()), ..Default::default() });
    };
    let mut models: Vec<Model> = Vec::new();
    for model in listed.iter().filter(|m| m["visibility"] == "list") {
        let Some(slug) = model["slug"].as_str().filter(|s| !s.is_empty()) else { continue };
        if models.iter().any(|m| m.slug == slug) {
            continue;
        }
        let name = model["display_name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or(slug);
        models.push(Model {
            slug: slug.to_string(),
            name: name.to_string(),
            context: model["context_window"].as_u64().filter(|c| *c > 0),
            efforts: Efforts::read(&model["supported_reasoning_levels"]),
            default_effort: model["default_reasoning_level"].as_str().map(str::trim).filter(|level| !level.is_empty()).map(str::to_string),
        });
    }
    Ok(models)
}

/// What a request offers the model beyond conversation.
#[derive(Clone, Copy, Default)]
pub struct Offer<'a> {
    /// Tool definitions: namespaces of functions. None for a conversation.
    pub tools: &'a [serde_json::Value],
    /// Ask for reasoning sealed, to hand back with the results of the calls
    /// it led to. A model that reasons needs it to carry on where it was.
    pub sealed_reasoning: bool,
    /// How hard to think, by a level the model lists. None leaves it to the
    /// model's own default: nothing about effort is sent at all.
    pub effort: Option<&'a str>,
    /// Whether a tool's result may carry pictures to the model. When not,
    /// each picture is said to have been left out.
    pub images: bool,
}

/// The key under which a kept tool result holds its pictures, as data URLs.
pub const IMAGES: &str = "chat_images";
/// How many of the latest pictures are sent; older ones are said to be left out.
const PICTURES: usize = 2;

/// A tool result as it is sent: text, or, when it carries pictures and
/// they may be sent, the text and then the pictures.
fn result_output(output: &str, send_pictures: bool) -> serde_json::Value {
    let Ok(serde_json::Value::Object(mut body)) = serde_json::from_str::<serde_json::Value>(output) else { return output.into() };
    let Some(serde_json::Value::Array(pictures)) = body.remove(IMAGES) else { return output.into() };
    if !send_pictures {
        body.insert("pictures".into(), format!("{} picture(s) left out of this request", pictures.len()).into());
        return serde_json::Value::Object(body).to_string().into();
    }
    let mut parts = vec![serde_json::json!({ "type": "input_text", "text": serde_json::Value::Object(body).to_string() })];
    parts.extend(pictures.into_iter().filter_map(|url| url.as_str().map(|url| serde_json::json!({ "type": "input_image", "image_url": url }))));
    serde_json::Value::Array(parts)
}

/// The body of a request for a reply. Without tools it is five fields,
/// every message as plain text: the preview refuses most others, and a
/// stored or unstreamed response outright. With tools, their definitions go
/// too and the conversation goes as typed items, calls and results in the
/// order they happened. An effort that was picked goes as `reasoning.effort`
/// in either; the default is said by saying nothing, and a change of effort
/// is never put into the conversation itself.
pub fn request_body(model: &str, instructions: &str, input: &[Item], offer: Offer) -> serde_json::Value {
    let mut body = serde_json::json!({
        "model": model,
        "instructions": instructions,
        "store": false,
        "stream": true,
    });
    if let Some(effort) = offer.effort {
        body["reasoning"] = serde_json::json!({ "effort": effort });
    }
    if offer.tools.is_empty() {
        // Nothing on offer, so nothing but what was said: a call made when
        // there were tools means nothing to a request that has none.
        let said: Vec<serde_json::Value> =
            input.iter().filter_map(Item::said).map(|(role, content)| serde_json::json!({ "role": role, "content": content })).collect();
        body["input"] = said.into();
        return body;
    }
    // Pictures go only with the latest results that have them, and only as many as are worth the room.
    let with_pictures = |item: &&Item| matches!(item, Item::Result { output, .. } if output.contains(IMAGES));
    let latest: Vec<*const Item> = if offer.images { input.iter().rev().filter(with_pictures).take(PICTURES).map(|i| i as *const Item).collect() } else { Vec::new() };
    let sent: Vec<serde_json::Value> = input
        .iter()
        .filter(|item| !matches!(item, Item::Intent { .. }) && (offer.sealed_reasoning || !item.reasoning()))
        .map(|item| match item {
            Item::Result { call_id, output } if output.contains(IMAGES) => serde_json::json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": result_output(output, latest.contains(&(item as *const Item))),
            }),
            item => item.stored(),
        })
        .collect();
    body["input"] = sent.into();
    body["tools"] = offer.tools.into();
    if offer.sealed_reasoning {
        body["include"] = serde_json::json!(["reasoning.encrypted_content"]);
    }
    body
}

/// What a turn spent, as the Responses API counts it: `input` includes what
/// was read from cache, `output` includes reasoning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
}

impl Usage {
    fn read(usage: &serde_json::Value) -> Option<Self> {
        let n = |v: &serde_json::Value| v.as_u64().unwrap_or(0);
        usage.is_object().then(|| Self {
            input: n(&usage["input_tokens"]),
            output: n(&usage["output_tokens"]),
            cached: n(&usage["input_tokens_details"]["cached_tokens"]),
        })
    }
}

/// What a stream says, reduced to what a turn does with it.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// More of the reply.
    Text(String),
    /// More of a refusal, shown as the reply is.
    Refusal(String),
    /// The model has begun a function call. Nothing is run on this: it is
    /// only something to show while the arguments arrive.
    Call {
        id: String,
        name: String,
    },
    /// The reply is whole. Only this makes a turn a success, and only what
    /// it carries is acted on.
    Completed {
        usage: Option<Usage>,
        /// The reply's text as the finished response gives it, for a stream that sent no deltas.
        text: Option<String>,
        refused: bool,
        /// Everything the reply put out that may be sent back, in order.
        output: Vec<Item>,
    },
    /// The stream contradicted itself, so nothing in it can be acted on.
    Broken(String),
    /// The reply stopped short of its end, by a limit or a filter.
    Incomplete {
        reason: Option<String>,
        usage: Option<Usage>,
    },
    Failed(ApiError),
}

/// Read one event's JSON on its own. See [`Assembly::read`].
pub fn read_event(data: &str) -> Option<Update> {
    Assembly::default().read(data)
}

/// A function call as far as the stream has told it.
#[derive(Default)]
struct Arriving {
    item: Option<String>,
    call: Option<String>,
    arguments: String,
}

/// A reply being put together from its stream. Function calls arrive in
/// pieces, several at once, each piece saying which output item it belongs
/// to; the finished response then says everything again. The pieces are
/// followed here only to check them: what is acted on is the finished
/// output, once, and a stream whose pieces disagree with it is not trusted.
#[derive(Default)]
pub struct Assembly {
    arriving: std::collections::BTreeMap<u64, Arriving>,
    done: std::collections::BTreeMap<u64, serde_json::Value>,
}

impl Assembly {
    /// The call a piece belongs to, by where it is in the output or by the item's id.
    fn arriving(&mut self, event: &serde_json::Value) -> Option<&mut Arriving> {
        match event["output_index"].as_u64() {
            Some(index) => self.arriving.get_mut(&index),
            None => {
                let item = event["item_id"].as_str()?;
                self.arriving.values_mut().find(|call| call.item.as_deref() == Some(item))
            }
        }
    }

    /// Read one event's JSON. Lifecycle events, reasoning, and kinds this
    /// build doesn't know all read as nothing: a stream may say more than is
    /// used here, and what a model thought to itself is never shown.
    pub fn read(&mut self, data: &str) -> Option<Update> {
        let event: serde_json::Value = serde_json::from_str(data).ok()?;
        let delta = || event["delta"].as_str().filter(|d| !d.is_empty()).map(str::to_string);
        let response = &event["response"];
        let broken = |why: &str| Some(Update::Broken(why.to_string()));
        match event["type"].as_str()? {
            "response.output_text.delta" => delta().map(Update::Text),
            "response.refusal.delta" => delta().map(Update::Refusal),
            "response.output_item.added" if event["item"]["type"] == "function_call" => {
                let item = &event["item"];
                let Some(index) = event["output_index"].as_u64() else { return broken("a tool call arrived without its place in the reply") };
                let id = |field: &str| item[field].as_str().filter(|id| !id.is_empty()).map(str::to_string);
                let arriving = Arriving { item: id("id"), call: id("call_id"), arguments: item["arguments"].as_str().unwrap_or_default().to_string() };
                if self.arriving.insert(index, arriving).is_some() {
                    return broken("two tool calls arrived in the same place in the reply");
                }
                Some(Update::Call { id: id("call_id")?, name: id("name")? })
            }
            "response.function_call_arguments.delta" => {
                let piece = event["delta"].as_str().unwrap_or_default().to_string();
                match self.arriving(&event) {
                    Some(call) => call.arguments.push_str(&piece),
                    None => return broken("part of a tool call arrived for a call that was never begun"),
                }
                None
            }
            "response.function_call_arguments.done" => {
                let whole = event["arguments"].as_str().map(str::to_string);
                match (self.arriving(&event), whole) {
                    (None, _) => broken("a tool call ended that was never begun"),
                    (Some(call), Some(whole)) if !call.arguments.is_empty() && call.arguments != whole => broken("a tool call's arguments arrived incomplete"),
                    (Some(call), Some(whole)) => {
                        call.arguments = whole;
                        None
                    }
                    _ => None,
                }
            }
            "response.output_item.done" => {
                let item = &event["item"];
                let index = event["output_index"].as_u64().unwrap_or_else(|| self.done.keys().next_back().map_or(0, |last| last + 1));
                if item["type"] == "function_call"
                    && let Some(call) = self.arriving.get(&index)
                {
                    let same_call = call.call.as_deref().is_none_or(|id| item["call_id"].as_str() == Some(id));
                    let same_arguments = call.arguments.is_empty() || item["arguments"].as_str() == Some(call.arguments.as_str());
                    if !same_call || !same_arguments {
                        return broken("a tool call ended differently from how it arrived");
                    }
                }
                self.done.insert(index, item.clone());
                None
            }
            "response.completed" => {
                // The finished response is the last word. A stream that only
                // ever sent its items one by one is put together from those.
                let finished: Vec<serde_json::Value> = match response["output"].as_array().filter(|output| !output.is_empty()) {
                    Some(output) => output.clone(),
                    None => self.done.values().cloned().collect(),
                };
                let calls = |items: &[serde_json::Value]| -> Vec<(Option<String>, Option<String>, String)> {
                    let text = |item: &serde_json::Value, field: &str| item[field].as_str().filter(|t| !t.is_empty()).map(str::to_string);
                    items
                        .iter()
                        .filter(|i| i["type"] == "function_call")
                        .map(|i| (text(i, "call_id"), text(i, "name"), i["arguments"].as_str().unwrap_or_default().to_string()))
                        .collect()
                };
                let made = calls(&finished);
                if made.iter().any(|(id, name, _)| id.is_none() || name.is_none()) {
                    return broken("a tool call arrived without an id or a name");
                }
                if made.iter().enumerate().any(|(i, (id, ..))| made[..i].iter().any(|(earlier, ..)| earlier == id)) {
                    return broken("two tool calls arrived under the same id");
                }
                // Said twice, it must have been said the same both times.
                let streamed = calls(&self.done.values().cloned().collect::<Vec<_>>());
                if streamed.iter().any(|call| !made.contains(call)) {
                    return broken("the finished reply's tool calls differ from the ones that arrived");
                }
                let parts = || finished.iter().filter_map(|item| item["content"].as_array()).flatten();
                let said: String = parts().filter(|p| p["type"] == "output_text").filter_map(|p| p["text"].as_str()).collect();
                Some(Update::Completed {
                    usage: Usage::read(&response["usage"]),
                    text: (!said.is_empty()).then_some(said),
                    refused: parts().any(|p| p["type"] == "refusal"),
                    output: finished.iter().filter_map(kept).map(Item::Output).collect(),
                })
            }
            "response.incomplete" => Some(Update::Incomplete {
                reason: response["incomplete_details"]["reason"].as_str().and_then(|r| clip(r, 80)),
                usage: Usage::read(&response["usage"]),
            }),
            "response.failed" => Some(Update::Failed(ApiError::from_value(&response["error"]))),
            "error" => Some(Update::Failed(ApiError::from_value(if event["error"].is_object() { &event["error"] } else { &event }))),
            _ => None,
        }
    }
}

/// Turns bytes as they arrive into server-sent events. A chunk can end
/// anywhere: inside a character, a line or an event, or after several events.
/// So bytes are kept until a line is whole, and lines until an event is.
#[derive(Default)]
pub struct SseDecoder {
    bytes: Vec<u8>,
    data: Vec<String>,
    /// The last chunk ended on a carriage return, whose line feed may follow.
    after_cr: bool,
    started: bool,
}

impl SseDecoder {
    /// Take a chunk; return the `data` of every event it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut chunk = chunk;
        if chunk.is_empty() {
            return Vec::new();
        }
        if std::mem::take(&mut self.after_cr) && chunk.first() == Some(&b'\n') {
            chunk = &chunk[1..];
        }
        self.bytes.extend_from_slice(chunk);
        let mut events = Vec::new();
        let mut start = 0;
        while let Some(at) = self.bytes[start..].iter().position(|b| matches!(b, b'\n' | b'\r')) {
            let end = start + at;
            let mut next = end + 1;
            if self.bytes[end] == b'\r' {
                match self.bytes.get(next) {
                    Some(b'\n') => next += 1,
                    Some(_) => {}
                    None => self.after_cr = true,
                }
            }
            // Whole lines only, so a character split across chunks is whole again here.
            let line = String::from_utf8_lossy(&self.bytes[start..end]).into_owned();
            start = next;
            let line = if std::mem::replace(&mut self.started, true) { &line[..] } else { line.trim_start_matches('\u{feff}') };
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data).join("\n"));
                }
            } else if let Some(value) = line.strip_prefix("data") {
                // `data: x`, `data:x`, or `data` alone; a field merely starting with "data" is another field.
                match value.strip_prefix(':') {
                    Some(value) => self.data.push(value.strip_prefix(' ').unwrap_or(value).to_string()),
                    None if value.is_empty() => self.data.push(String::new()),
                    None => {}
                }
            }
            // Comments (`: keep-alive`) and the other fields carry nothing used here.
        }
        self.bytes.drain(..start);
        events
    }
}

/// A reply on its way.
pub struct Stream {
    response: reqwest::Response,
    decoder: SseDecoder,
    assembly: Assembly,
    ready: VecDeque<Update>,
    over: bool,
}

/// Ask for a reply. The status is looked at before anything reads the body
/// as a stream: an error here is an ordinary response.
pub async fn start(http: &reqwest::Client, endpoints: &Endpoints, access: &str, body: &serde_json::Value) -> Result<Stream, ApiError> {
    let request = http.post(&endpoints.responses).bearer_auth(access).header("Accept", "text/event-stream").json(body);
    let response = match tokio::time::timeout(HEADERS_TIMEOUT, request.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(e)) => return Err(ApiError::network(network_error(e))),
        Err(_) => return Err(ApiError::network("OpenAI didn't answer in time".into())),
    };
    if !response.status().is_success() {
        return Err(ApiError::from_response(response).await);
    }
    Ok(Stream { response, decoder: SseDecoder::default(), assembly: Assembly::default(), ready: VecDeque::new(), over: false })
}

impl Stream {
    /// The next thing the reply says. `None` is the connection ending, which
    /// on its own is not the reply finishing: only `Completed` is.
    pub async fn next(&mut self) -> Option<Update> {
        loop {
            if let Some(update) = self.ready.pop_front() {
                return Some(update);
            }
            if self.over {
                return None;
            }
            match tokio::time::timeout(IDLE_TIMEOUT, self.response.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    for data in self.decoder.push(&chunk) {
                        if let Some(update) = self.assembly.read(&data) {
                            // Nothing after a stream that can't be trusted is read.
                            self.over |= matches!(update, Update::Broken(_));
                            self.ready.push_back(update);
                        }
                    }
                }
                Ok(Ok(None)) => self.over = true,
                Ok(Err(e)) => {
                    self.over = true;
                    return Some(Update::Failed(ApiError::network(format!("the reply stopped arriving ({})", network_error(e)))));
                }
                Err(_) => {
                    self.over = true;
                    return Some(Update::Failed(ApiError::network("the reply stopped arriving".into())));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chatgpt::testing::{self, Fixture};

    fn decode(chunks: &[&[u8]]) -> Vec<String> {
        let mut decoder = SseDecoder::default();
        chunks.iter().flat_map(|chunk| decoder.push(chunk)).collect()
    }

    #[test]
    fn events_survive_any_chunking() {
        let stream = "event: a\ndata: {\"x\":\"héllo 🌼\"}\n\n: keep-alive\n\ndata: one\ndata: two\n\ndata:tight\r\n\r\ndatax: no\ndata\n\nid: 7\nretry: 5\n\ndata: last\n\n";
        let whole = decode(&[stream.as_bytes()]);
        assert_eq!(whole, ["{\"x\":\"héllo 🌼\"}", "one\ntwo", "tight", "", "last"]);
        // Cut at every byte, including inside the accent and the flower, and
        // one byte at a time: the same events come out.
        let bytes = stream.as_bytes();
        for cut in 1..bytes.len() {
            assert_eq!(decode(&[&bytes[..cut], &bytes[cut..]]), whole, "cut at {cut}");
        }
        let each: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(decode(&each), whole);
    }

    #[test]
    fn line_endings_of_every_kind_end_a_line_once() {
        assert_eq!(decode(&[b"data: a\r\n\r\ndata: b\r\rdata: c\n\n"]), ["a", "b", "c"]);
        // A CRLF split between chunks is one line ending, not two.
        assert_eq!(decode(&[b"data: a\r", b"\ndata: b\r", b"\n\r", b"\n"]), ["a\nb"]);
        assert_eq!(decode(&["\u{feff}data: bom\n\n".as_bytes()]), ["bom"]);
        // An event not yet ended by a blank line isn't one.
        assert!(decode(&[b"data: pending\n"]).is_empty());
    }

    #[test]
    fn stream_events_map_to_what_a_turn_does() {
        let read = |json: serde_json::Value| read_event(&json.to_string());
        assert_eq!(read(serde_json::json!({"type": "response.output_text.delta", "delta": "Hi"})), Some(Update::Text("Hi".into())));
        assert_eq!(read(serde_json::json!({"type": "response.refusal.delta", "delta": "No"})), Some(Update::Refusal("No".into())));
        // The finished text is not more text; lifecycle, reasoning and unknown events say nothing.
        for quiet in [
            serde_json::json!({"type": "response.created", "response": {"id": "resp_1"}}),
            serde_json::json!({"type": "response.in_progress"}),
            serde_json::json!({"type": "response.output_text.done", "text": "Hi there"}),
            serde_json::json!({"type": "response.reasoning_summary_text.delta", "delta": "thinking privately"}),
            serde_json::json!({"type": "response.reasoning_text.delta", "delta": "thinking privately"}),
            serde_json::json!({"type": "response.something_new", "delta": "x"}),
            serde_json::json!({"no": "type"}),
        ] {
            assert_eq!(read(quiet.clone()), None, "{quiet}");
        }
        assert_eq!(read_event("[DONE]"), None, "the sentinel is not completion");
        assert_eq!(read_event("not json"), None);
        let completed = serde_json::json!({"type": "response.completed", "response": {
            "output": [{"type": "reasoning", "summary": []}, {"type": "message", "content": [{"type": "output_text", "text": "Hi there"}]}],
            "usage": {"input_tokens": 120, "input_tokens_details": {"cached_tokens": 100}, "output_tokens": 30, "output_tokens_details": {"reasoning_tokens": 20}},
        }});
        assert_eq!(
            read(completed),
            Some(Update::Completed {
                usage: Some(Usage { input: 120, output: 30, cached: 100 }),
                text: Some("Hi there".into()),
                refused: false,
                // Reasoning that isn't sealed can't be sent back, so it isn't kept; the message is, without an id.
                output: vec![Item::Output(
                    serde_json::json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Hi there"}]})
                )],
            })
        );
        assert_eq!(
            read(serde_json::json!({"type": "response.incomplete", "response": {"incomplete_details": {"reason": "max_output_tokens"}}})),
            Some(Update::Incomplete { reason: Some("max_output_tokens".into()), usage: None })
        );
        let Some(Update::Failed(failed)) = read(serde_json::json!({"type": "response.failed", "response": {"error": {
            "code": "subscription_sharing_usage_limit_exceeded", "message": "Limit reached.\nResets at 5pm.",
        }}})) else {
            panic!()
        };
        assert_eq!(failed.problem(), Problem::UsageLimit);
        assert!(failed.text().contains("https://chatgpt.com/settings/usage") && failed.text().contains("Limit reached. Resets at 5pm."));
        for event in [
            serde_json::json!({"type": "error", "code": "subscription_sharing_usage_unavailable", "message": "later"}),
            serde_json::json!({"type": "error", "error": {"code": "subscription_sharing_user_unavailable", "message": "later"}}),
        ] {
            let Some(Update::Failed(failed)) = read(event) else { panic!() };
            assert_eq!(failed.problem(), Problem::Unavailable);
        }
    }

    #[test]
    fn errors_are_sorted_by_what_to_do_about_them() {
        let coded = |code: &str, status: u16| ApiError { code: Some(code.into()), status: Some(status), ..Default::default() };
        assert_eq!(coded("subscription_sharing_invalid_user", 401).problem(), Problem::InvalidUser);
        assert_eq!(coded("subscription_sharing_user_not_eligible", 403).problem(), Problem::NotEligible);
        assert_eq!(coded("chatpass_v2_scope_not_authorized", 403).problem(), Problem::Grant);
        assert_eq!(coded("chatpass_v2_invalid_authorization_context", 403).problem(), Problem::Grant);
        assert_eq!(coded("subscription_sharing_route_not_supported", 403).problem(), Problem::Route);
        assert_eq!(coded("subscription_sharing_unsupported_capability", 400).problem(), Problem::Unsupported);
        assert_eq!(coded("subscription_sharing_usage_limit_exceeded", 429).problem(), Problem::UsageLimit);
        assert_eq!(coded("subscription_sharing_workplace_individual_usage_limit_exceeded", 429).problem(), Problem::UsageLimit);
        assert_eq!(coded("subscription_sharing_usage_unavailable", 503).problem(), Problem::Unavailable);
        let bare = |status: u16| ApiError { status: Some(status), ..Default::default() };
        assert_eq!(
            [bare(401).problem(), bare(403).problem(), bare(503).problem(), bare(418).problem()],
            [Problem::Unauthorized, Problem::NotEligible, Problem::Unavailable, Problem::Other]
        );
        let unsupported =
            ApiError { param: Some("tools[0]".into()), request_id: Some("req_123".into()), ..coded("subscription_sharing_unsupported_capability", 400) };
        assert!(unsupported.text().contains("tools[0]") && unsupported.text().ends_with("Request ID: req_123."), "{}", unsupported.text());
        // A usage limit never suggests paying some other way.
        let limit = coded("subscription_sharing_usage_limit_exceeded", 429).text();
        assert!(limit.contains("paused") && !limit.to_lowercase().contains("api key"), "{limit}");
    }

    #[tokio::test]
    async fn the_catalog_keeps_listed_models_in_the_servers_order() {
        let fixture = Fixture::start().await;
        fixture.on(
            "GET",
            "/v1/models",
            testing::json(
                200,
                serde_json::json!({"models": [
                    {"slug": "zeta", "display_name": "Zeta", "visibility": "list", "context_window": 400000, "default_reasoning_level": "medium",
                     "supported_reasoning_levels": [
                        {"effort": "low", "description": "Fast"}, {"effort": "medium"}, {"effort": ""}, {"effort": "low", "description": "Again"},
                        {"description": "no effort"}, {"effort": "xhigh", "description": "  "}, {"effort": "from-the-future"}]},
                    {"slug": "hidden", "display_name": "Hidden", "visibility": "hide"},
                    {"slug": "alpha", "display_name": "Alpha", "visibility": "list", "supported_reasoning_levels": []},
                    {"slug": "unnamed", "visibility": "list", "supported_reasoning_levels": [{"effort": "high"}], "default_reasoning_level": " "},
                    {"display_name": "No slug", "visibility": "list"},
                    {"slug": "zeta", "display_name": "Zeta again", "visibility": "list"},
                    {"slug": "no-visibility", "display_name": "Unsaid"},
                ]}),
            ),
        );
        let models = models(&fixture.http(), &fixture.endpoints(), "the-access-token").await.unwrap();
        assert_eq!(
            models,
            [
                Model {
                    efforts: Efforts::Listed(vec![
                        Effort { id: "low".into(), description: Some("Fast".into()) },
                        Effort { id: "medium".into(), description: None },
                        Effort { id: "xhigh".into(), description: None },
                        // A level this build has never heard of is kept as the catalog named it.
                        Effort { id: "from-the-future".into(), description: None },
                    ]),
                    default_effort: Some("medium".into()),
                    ..Model::plain("zeta", "Zeta", Some(400000))
                },
                Model { efforts: Efforts::Listed(Vec::new()), ..Model::plain("alpha", "Alpha", None) },
                Model { efforts: Efforts::Listed(vec![Effort { id: "high".into(), description: None }]), ..Model::plain("unnamed", "unnamed", None) },
            ]
        );
        // Several levels are a choice. None, or one, or a catalog that didn't say, is nothing to choose between.
        assert_eq!(models[0].efforts.choices().len(), 4);
        assert!(models[0].efforts.has("xhigh") && !models[0].efforts.has("high"));
        assert!(models[1].efforts.choices().is_empty() && models[2].efforts.choices().is_empty() && !models[2].efforts.has("high"));
        assert!(Efforts::Unknown.choices().is_empty() && Efforts::read(&serde_json::Value::Null) == Efforts::Unknown);
        assert_ne!(Efforts::read(&serde_json::json!([])), Efforts::Unknown, "saying there are none is not the same as not saying");
        let request = fixture.last("GET", "/v1/models");
        assert_eq!(request.header("authorization"), Some("Bearer the-access-token"));
        assert_eq!(request.header("accept"), Some("application/json"));
        // An API-key style catalog (`data`) isn't taken for this one, and an empty one is empty.
        fixture.on("GET", "/v1/models", testing::json(200, serde_json::json!({"data": [{"id": "gpt"}]})));
        assert!(super::models(&fixture.http(), &fixture.endpoints(), "t").await.is_err());
        fixture.on("GET", "/v1/models", testing::json(200, serde_json::json!({"models": []})));
        assert_eq!(super::models(&fixture.http(), &fixture.endpoints(), "t").await.unwrap(), []);
    }

    #[tokio::test]
    async fn the_catalog_waits_out_passing_trouble_but_not_a_refusal() {
        let fixture = Fixture::start().await;
        fixture.script(
            "GET",
            "/v1/models",
            vec![
                testing::json(503, serde_json::json!({"error": {"code": "subscription_sharing_usage_unavailable", "message": "later"}})),
                testing::json(503, serde_json::json!({"detail": "direct routing is not enabled"})),
                testing::json(200, serde_json::json!({"models": [{"slug": "m", "display_name": "M", "visibility": "list"}]})),
            ],
        );
        assert_eq!(models(&fixture.http(), &fixture.endpoints(), "t").await.unwrap().len(), 1);
        assert_eq!(fixture.count("GET", "/v1/models"), 3);

        fixture.on("GET", "/v1/models", testing::json(503, serde_json::json!({"detail": "still down"})));
        let down = models(&fixture.http(), &fixture.endpoints(), "t").await.unwrap_err();
        assert_eq!((down.problem(), down.detail.as_deref()), (Problem::Unavailable, Some("still down")));
        assert_eq!(fixture.count("GET", "/v1/models"), 6, "three tries, no more");

        fixture.on(
            "GET",
            "/v1/models",
            testing::json(403, serde_json::json!({"error": {"code": "subscription_sharing_user_not_eligible", "message": "no"}}))
                .header("x-request-id", "req_9"),
        );
        let refused = models(&fixture.http(), &fixture.endpoints(), "t").await.unwrap_err();
        assert_eq!((refused.problem(), refused.request_id.as_deref()), (Problem::NotEligible, Some("req_9")));
        assert_eq!(fixture.count("GET", "/v1/models"), 7, "a refusal isn't asked again");
    }

    #[test]
    fn a_request_has_exactly_the_fields_the_preview_takes() {
        let body = request_body("m-1", "Be brief.", &[Item::user("Hi"), Item::assistant("Hello"), Item::user("Again")], Offer::default());
        assert_eq!(
            body,
            serde_json::json!({
                "model": "m-1",
                "instructions": "Be brief.",
                "input": [{"role": "user", "content": "Hi"}, {"role": "assistant", "content": "Hello"}, {"role": "user", "content": "Again"}],
                "store": false,
                "stream": true,
            })
        );
    }

    #[test]
    fn what_is_kept_reads_back_as_it_was_and_rows_from_before_tools_still_read() {
        // Rows written before there were tools: plain messages, as they are still written without tools.
        let old: Vec<Item> = serde_json::from_str(r#"[{"role":"user","content":"Hi"},{"role":"assistant","content":"Hello"}]"#).unwrap();
        assert_eq!(old, [Item::user("Hi"), Item::assistant("Hello")]);
        assert_eq!(serde_json::to_value(&old).unwrap(), serde_json::json!([{"role": "user", "content": "Hi"}, {"role": "assistant", "content": "Hello"}]));
        let call =
            serde_json::json!({"type": "function_call", "call_id": "c1", "namespace": "workspace", "name": "read_file", "arguments": "{\"path\":\"a\"}"});
        let all = vec![
            Item::user("Read a"),
            Item::Output(serde_json::json!({"type": "reasoning", "summary": [], "encrypted_content": "sealed"})),
            Item::Output(
                serde_json::json!({"type": "message", "role": "assistant", "phase": "commentary", "content": [{"type": "output_text", "text": "Reading."}]}),
            ),
            Item::Output(call.clone()),
            Item::Intent { call_id: "c1".into() },
            Item::result("c1", "{\"status\":\"ok\"}"),
        ];
        let kept: Vec<String> = all.iter().map(|item| serde_json::to_string(item).unwrap()).collect();
        let back: Vec<Item> = kept.iter().map(|row| serde_json::from_str(row).unwrap()).collect();
        assert_eq!(back, all);
        assert_eq!(
            all[3].call(),
            Some(Call { id: "c1".into(), name: "read_file".into(), namespace: Some("workspace".into()), arguments: "{\"path\":\"a\"}".into() })
        );
        assert_eq!(all[2].said(), Some((Speaker::Assistant, "Reading.".into())));
        assert!(
            serde_json::from_str::<Item>(r#"{"content":"no speaker"}"#).is_err() && serde_json::from_str::<Item>(r#"{"type":"function_call_output"}"#).is_err()
        );

        // With tools on offer everything goes as typed items, except Chat's own note; without, only what was said.
        let tools = [serde_json::json!({"type": "namespace", "name": "workspace", "description": "d", "tools": []})];
        let sent = request_body("m", "i", &all, Offer { tools: &tools, sealed_reasoning: true, effort: None, images: true });
        assert_eq!(sent["input"].as_array().unwrap().len(), 5);
        assert_eq!(
            (&sent["input"][3], &sent["input"][4]),
            (&call, &serde_json::json!({"type": "function_call_output", "call_id": "c1", "output": "{\"status\":\"ok\"}"}))
        );
        assert_eq!((&sent["tools"], &sent["include"]), (&serde_json::json!(tools), &serde_json::json!(["reasoning.encrypted_content"])));
        assert!(sent.get("reasoning").is_none(), "the default effort is said by saying nothing");
        let unsealed = request_body("m", "i", &all, Offer { tools: &tools, sealed_reasoning: false, effort: None, images: true });
        assert!(unsealed.get("include").is_none() && !unsealed["input"].as_array().unwrap().iter().any(|item| item["type"] == "reasoning"));
        let plain = request_body("m", "i", &all, Offer::default());
        assert_eq!(plain["input"], serde_json::json!([{"role": "user", "content": "Read a"}, {"role": "assistant", "content": "Reading."}]));
        assert!(plain.get("tools").is_none() && plain.get("include").is_none() && plain.get("reasoning").is_none());
        // A picked effort goes in the body's own field, with tools or without, sealed or not,
        // and never into the conversation.
        for offer in [
            Offer { tools: &tools, sealed_reasoning: true, effort: Some("high"), images: true },
            Offer { tools: &tools, sealed_reasoning: false, effort: Some("high"), images: true },
            Offer { effort: Some("high"), ..Offer::default() },
        ] {
            let sent = request_body("m", "i", &all, offer);
            assert_eq!(sent["reasoning"], serde_json::json!({"effort": "high"}));
            assert_eq!(sent.get("include").is_some(), offer.sealed_reasoning, "sealing is asked for or not whatever the effort");
            assert!(!sent["input"].to_string().contains("configuration_update") && !sent["input"].to_string().contains("effort"));
        }
    }

    #[test]
    fn pictures_go_with_the_latest_results_that_have_them_or_are_said_to_be_left_out() {
        let shot = |n: u8| Item::result(format!("c{n}"), serde_json::json!({"status": "ok", "text": format!("shot {n}"), IMAGES: [format!("data:image/png;base64,{n}")]}).to_string());
        let all = vec![Item::user("Look"), shot(1), shot(2), shot(3), Item::result("c4", "{\"status\":\"ok\"}")];
        let tools = [serde_json::json!({"type": "namespace", "name": "workspace", "description": "d", "tools": []})];
        let sent = request_body("m", "i", &all, Offer { tools: &tools, sealed_reasoning: false, effort: None, images: true });
        let outputs: Vec<&serde_json::Value> = sent["input"].as_array().unwrap()[1..].iter().map(|i| &i["output"]).collect();
        // The oldest is text that says its picture was left out; the two latest carry theirs.
        assert!(outputs[0].as_str().unwrap().contains("1 picture(s) left out") && !outputs[0].as_str().unwrap().contains("base64"));
        assert_eq!(outputs[1], &serde_json::json!([{"type": "input_text", "text": "{\"status\":\"ok\",\"text\":\"shot 2\"}"}, {"type": "input_image", "image_url": "data:image/png;base64,2"}]));
        assert_eq!(outputs[2][1]["image_url"], "data:image/png;base64,3");
        assert_eq!(outputs[3], &serde_json::json!("{\"status\":\"ok\"}"), "a result without pictures goes as it was");
        // Where pictures can't go, none does, and each result says so.
        let sent = request_body("m", "i", &all, Offer { tools: &tools, sealed_reasoning: false, effort: None, images: false });
        assert!(!sent.to_string().contains("input_image") && sent.to_string().contains("left out of this request"));
    }

    #[test]
    fn a_call_is_followed_piece_by_piece_and_taken_only_from_the_finished_reply() {
        let call = testing::call("c1", "read_file", serde_json::json!({"path": "src/lib.rs", "root": null}));
        let output =
            [testing::reasoning("sealed"), testing::message("Reading."), call.clone(), testing::call("c2", "glob", serde_json::json!({"pattern": "*"}))];
        let mut assembly = Assembly::default();
        let mut updates: Vec<Update> = testing::arriving(&output).iter().filter_map(|event| assembly.read(&event.to_string())).collect();
        // While it arrives: the text, and that two calls have begun. Nothing to run.
        assert_eq!(
            updates,
            [
                Update::Text("Rea".into()),
                Update::Text("din".into()),
                Update::Text("g.".into()),
                Update::Call { id: "c1".into(), name: "read_file".into() },
                Update::Call { id: "c2".into(), name: "glob".into() },
            ]
        );
        updates.extend(assembly.read(&testing::finished(&output, 7, 3).to_string()));
        let Some(Update::Completed { output: kept, text, usage, refused }) = updates.pop() else { panic!() };
        assert_eq!((text.as_deref(), usage, refused), (Some("Reading."), Some(Usage { input: 7, output: 3, cached: 0 }), false));
        // In order, without ids, the calls under their own call ids with their namespace.
        let kinds: Vec<&str> = kept.iter().map(|item| if let Item::Output(v) = item { v["type"].as_str().unwrap() } else { "?" }).collect();
        assert_eq!(kinds, ["reasoning", "message", "function_call", "function_call"]);
        assert!(!serde_json::to_string(&kept).unwrap().contains("\"id\""), "{kept:?}");
        assert_eq!(
            kept[2].call().unwrap(),
            Call { id: "c1".into(), name: "read_file".into(), namespace: Some("workspace".into()), arguments: call["arguments"].as_str().unwrap().into() }
        );

        // A reply that only ever sent its items one by one, and finishes with an empty list, is the items it sent.
        let mut assembly = Assembly::default();
        for event in testing::arriving(&output) {
            assembly.read(&event.to_string());
        }
        let Some(Update::Completed { output: kept, .. }) = assembly.read(&testing::finished(&[], 1, 1).to_string()) else { panic!() };
        assert_eq!(kept.iter().filter_map(Item::call).map(|call| call.id).collect::<Vec<_>>(), ["c1", "c2"]);
        // A call without an id can't be answered, so the reply it is in can't be acted on.
        let mut nameless = call.clone();
        nameless.as_object_mut().unwrap().remove("call_id");
        assert!(matches!(read_event(&testing::finished(&[nameless], 1, 1).to_string()), Some(Update::Broken(_))));
        // Something this build never asked for isn't kept to be sent back.
        let hosted = serde_json::json!({"type": "web_search_call", "id": "ws_1", "status": "completed"});
        let Some(Update::Completed { output: kept, .. }) = read_event(&testing::finished(&[hosted, testing::message("Hi")], 1, 1).to_string()) else {
            panic!()
        };
        assert_eq!(kept.len(), 1);
    }
}
