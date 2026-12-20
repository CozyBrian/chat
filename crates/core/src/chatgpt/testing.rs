//! For tests only: a stand-in for OpenAI on this machine, and keys to sign
//! ID tokens with. Nothing here is built into the app, no request leaves the
//! machine, and the keys were made for these tests and guard nothing.
use super::{Endpoints, ISSUER, SCOPES, Service, SignInKind, credentials::MemoryStore, now_secs};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The id the stand-in publishes its key under.
pub const KID: &str = "test-key-1";
/// The key the stand-in signs ID tokens with (PKCS#1 DER, base64). Made for these tests; it guards nothing.
pub const KEY_DER: &str = "MIIEpAIBAAKCAQEA8E++jsJp6fl/f3EvJ3ulSBVgKsMcqp5XaVq/bo6vU8bmISqPtEBAWov459HcKpiyXf6E1+2ACTgeAID+HIm7vkieD7pcOY\
     TJ/bT3pt4K/XAYZ819H7Jk75Ef3dZIq6l0TiYv7Q+Lgz/JfeYIsj1lZWFu1cxb3HgIvtGVlCAIuFGoQdaQvKb0zv8z9cycuAOHD7VtK6OS/Ikn\
     9gtU0JTeQAXbx4z2sAQdGFsSzM1QUppwyFGKuKihQFGJno6XqVL5xESlF2tGor4NFOm9nVkHoI6yT3i/1S5ZxlrGxrwNUXd+es71f0MNHXHQVx\
     RhQHDS7rwBcnSoY0A5gtG1Yf/bKwIDAQABAoIBADeePTxNQrYkSJ32VDOPKnHEgL1k6v2SKCj6F9Q+sdVx81E5yIivVjWer7z3lT1GmgGnJpfT\
     IA8CLe9v62AvgIRJyktZln65fQZ7G9ZDDcgaaYucw5jScQoBTJ7LOYaBcamkrPLw5hk6aif5VYnrK8yLAFv7MEeWgG+pkjT2NQ5zZOj+Ya9pbf\
     GH4yK40aMFo2vbVDX38rHtjW8+Ga+5MCqJ9LLet44qaQctAv5TEH9ZNjW9lGPkJ6MXHS2BK5NbYXbSQchWE+lKxC7U9Km2Szo9U5spocwHNnAV\
     dB+o71CRwc8pZKX8qdl7Mi9KB4/7MPEQF63Yo6EvfJw+ffpwcgECgYEA/LC8DltARP089I8OEAakFqKUcRIDVqHXQluL5YQIR3/AutVUj2hEw4\
     hNG1NmJvWnkMAoXQ0MetxsmBO0vLlw5bAmswG2gn45awS1OyXJFcRCBV36qLx9h9nZgmI7zBoAl13mvfgDUX1OTOahmFtDK/hAB795wHwD+YBZ\
     XT2yan0CgYEA83WA8fH0xgxCcF62Gs4lAFVi37lJIs26jIsuRXqtiS+ganODTJlEW/dg99KvSGCQwYjoMoGb9JSF4leSJArFGkCcc0GXH/e2oi\
     vdfz+/qKuMK/1rx1al+gl4A8QlRJEZsrWP2UtHBt0VRjuVgSpDPXCGoSj7sOs7v0WF8aUjpMcCgYBpfd8En1PVeWNZNd/JEPyv9m/CRKLgJ/CV\
     42IkD1rlfpAXb7g9pmoOt3h5T/f1i9jItXAkaK4tHJi5ZICvyTs4qLF/SdfH4qpV40FF0CCC1cw6MWHTz90YOfp0VE5ihvh4ONt7s26vNoDZ2e\
     7cjD0eviT9FxLdKOj/4HVuV7OEgQKBgQDDno/MWCDYnXMo/UEPisI6YWF/6E42s92IHjFAzJDxoR4hSs2eV6yQxNXaayRCYK0PhOUl5/Sa8lgd\
     hUW8xhaXwIC1L2ex3QWXiu1/2IY0jhqkIg1e72WP4dnYFNvpGznt2WtLKuxYPH5in2/CiGXc0TSr+9U409p/FurIPmvEcwKBgQC923scVG5Qbl\
     fhH7HCE6UiW+A3fD/xQXVqqRlwg1jFMCtuqoPZyVaRD/OIxtq6rAj904yLQIqQi+i0awCJAZUJAG/X4loZzYDUEprkRRybUh20k4UCWzDJSlGh\
     7ZREyOh/0A4dCW1sxOjBkkmM+GZn2MjmKfhX+tRy5zSJHDcnxQ==";
/// Its modulus, as its JWKS entry gives it.
pub const KEY_N: &str = "8E--jsJp6fl_f3EvJ3ulSBVgKsMcqp5XaVq_bo6vU8bmISqPtEBAWov459HcKpiyXf6E1-2ACTgeAID-HIm7vkieD7pcOYTJ_bT3pt4K_XAYZ8\
     19H7Jk75Ef3dZIq6l0TiYv7Q-\
     Lgz_JfeYIsj1lZWFu1cxb3HgIvtGVlCAIuFGoQdaQvKb0zv8z9cycuAOHD7VtK6OS_Ikn9gtU0JTeQAXbx4z2sAQdGFsSzM1QUppwyFGKuKihQ\
     FGJno6XqVL5xESlF2tGor4NFOm9nVkHoI6yT3i_1S5ZxlrGxrwNUXd-es71f0MNHXHQVxRhQHDS7rwBcnSoY0A5gtG1Yf_bKw";
/// A key the stand-in doesn't publish, for forging with.
pub const OTHER_KEY_DER: &str = "MIIEogIBAAKCAQEAmmq4H+EbZ2rGCj675goEfzrDCxAzjmzy5b23Oz+uBIbuVppr70F00LmjfBkOW+YG29UI3QYxunspXt2W7nz7zt69OFeiJb\
     KGjo+6Pl63HkS3B92lqUFBHkk+XKGyJRsNt6Iav5/na8Hw1LCMybVWjafWgvBhfr3bWaSomsK8SvhAx1+8jTvvAMu5FrsL3RMSXpgtYQR5rpCW\
     JRZNHhC4b4uCKHLdFU6zHUSFK5kegjmFlUEUhCJKBV5noIcSxTjBV5FQ41a87RgY4oG0AwzHXKMkIUaKKjeGJ1q6TF6mmpewGsrE1nYvTEPt6I\
     P1ZiCPcgjDif1z4Ex74+hsLT4kDQIDAQABAoIBADbpJkqn2P/gl0YDYvv9qfW4Zq1jeIH4OjP6T9Mw5OfVN6HyTdmJ1El5CirSGioR1XSNABbg\
     4gQnUeHbOJXcOgspZ+5GM3HmVzUQ5TDSq5mG4/NXHVbfzpE/iH6WPWw2f51CdvKXoUrPb52inp4H7xx2h7COXI0eZIcvJ4nJH/4kVcAKaMkGCd\
     +JqXGH1hfysdVOUD9q5R1yk9v+EDPv8UfXPbLhYKOpFIxueEjY4Ey3cGSr4foW75vyfrphBSYoh6lX+tRigoKHBuriI7sZzAi0eduBQ7a9SFjR\
     Dtnw2cwGtbiq/ots2l4wYl4JcgY2Y2rDuE2f6nvuXsJzY7GRBf0CgYEA13XPyd4jO0DgGpa/X66k02iGOC+GNqMdMdKpSzXtBLhZjx9N2QBtr8\
     R0PHpOOzmtBGXazvMKLgfG3r7Bm7kckCvGSB55NTeTasArg3x2RAM0MDMvRXFUpI0FHMPLrw/LiK3/WQwU8/uHewYoUrx46H1fbphtpBIiKz0Z\
     zehu7r8CgYEAt3iZtFGVyW1izdeYMttjXMjr0AYaEGEUlDhkjApM7OppToEpz4IPRIOQ7Uu5wWZdR6geeqrdirfkdu8nT8C5plMzDA94XI97rc\
     XKFUUXSTky0OkrGsKm2Ts8H5UIuf7x4OM8SYZCR2Xtr/dDls2Mb5zeo+BYolGwAMiHWPSUbDMCgYA67IJGH9UcyFJBk0aFIVr8YhKK3RxkZtl+\
     HbGk2vuWFeCQTqxYk1BsCFsNixlIAy75C+36OOdozUGq+xoxvz87gm04nfTiA+/x+tornGcvlHy6TdU4tZTDZ7mlMzrKBpTQLV2u+anlS72yfG\
     2cquSaGGd39IHPpBHqJ0yeTlnAOwKBgEQR550CI/uurNjII3zC7tOO7AarLOJk0ljHr25RqAbCVb29qECH9Zgq5AtWbB24F+WtF1nVqQp9fbMu\
     ubwaOgbemXLhDnvw9Ccd2gMYNjKBmTvvNoHgND0mgAELr0gqsZ0JUeXJfS+2PoBp0dbSfkcuwV+1rczTV+SCgczcOXEHAoGARAzzi5oPVWxCwN\
     FuyedHJUTGrHBsA21/IDQH7DmXKhwJ+cCXjfe9j/3Ec9yFSHxDJRB/jbDSqcjIbZPc93tmxdAyvz6iPdiDHTLAmU7auf1nEYasR0yH30YgZ9hd\
     Wh6+u/1uhu8IeFDGg6mhSlvGCJzN/wvoEd79M2ZJqwvbIE4=";

/// What an ID token for `client` says, good for an hour.
pub fn claims(client: &str, subject: &str, nonce: &str) -> serde_json::Value {
    let now = now_secs();
    serde_json::json!({
        "iss": ISSUER, "aud": client, "sub": subject, "nonce": nonce, "iat": now, "exp": now + 3600,
        "email": "user@example.com", "email_verified": true, "name": "A User",
    })
}

/// Sign claims as the stand-in would.
pub fn sign(claims: &serde_json::Value) -> String {
    sign_with(claims, KEY_DER, KID)
}

pub fn sign_with(claims: &serde_json::Value, key: &str, kid: &str) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some(kid.into());
    jsonwebtoken::encode(&header, claims, &jsonwebtoken::EncodingKey::from_rsa_der(&STANDARD.decode(key).unwrap())).unwrap()
}

/// A token that says it needs no signature.
pub fn unsigned(claims: &serde_json::Value) -> String {
    let part = |value: &serde_json::Value| URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).unwrap());
    format!("{}.{}.", part(&serde_json::json!({"alg": "none", "kid": KID})), part(claims))
}

/// A token signed with a shared secret: the published key's own modulus, as
/// someone hoping the verifier takes any algorithm would try.
pub fn hmac_signed(claims: &serde_json::Value) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    header.kid = Some(KID.into());
    jsonwebtoken::encode(&header, claims, &jsonwebtoken::EncodingKey::from_secret(KEY_N.as_bytes()).unwrap()).unwrap()
}

/// What the stand-in does once a streamed body's chunks are sent.
#[derive(Clone, Copy, PartialEq)]
pub enum After {
    /// End the body properly.
    End,
    /// Drop the connection mid-body.
    Drop,
    /// Say nothing more and keep the connection open.
    Hang,
}

#[derive(Clone)]
enum Body {
    Whole(Vec<u8>),
    Stream(Vec<Vec<u8>>, After),
}

/// What the stand-in answers a request with.
#[derive(Clone)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Body,
    /// How long it waits before answering at all.
    delay: Duration,
}

impl Reply {
    /// Set a header, in place of one of the same name.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.retain(|(had, _)| !had.eq_ignore_ascii_case(name));
        self.headers.push((name.into(), value.into()));
        self
    }
    pub fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

pub fn json(status: u16, body: serde_json::Value) -> Reply {
    Reply { status, headers: vec![("Content-Type".into(), "application/json".into())], body: Body::Whole(body.to_string().into_bytes()), delay: Duration::ZERO }
}

pub fn text(status: u16, body: &str) -> Reply {
    Reply { status, headers: vec![("Content-Type".into(), "text/plain".into())], body: Body::Whole(body.as_bytes().to_vec()), delay: Duration::ZERO }
}

/// A streamed body sent a chunk at a time, exactly as cut here.
pub fn stream(chunks: Vec<Vec<u8>>, after: After) -> Reply {
    Reply { status: 200, headers: vec![("Content-Type".into(), "text/event-stream".into())], body: Body::Stream(chunks, after), delay: Duration::ZERO }
}

/// Run `work` to its end on the provider's own runtime, where the stand-in
/// has to be started to go on serving: for tests that aren't async themselves.
pub fn block_on<F: std::future::Future>(work: F) -> F::Output {
    super::runtime().block_on(work)
}

/// One server-sent event carrying `event` as its data.
pub fn sse(event: serde_json::Value) -> String {
    format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap_or("message"))
}

/// A whole reply as a stream of events: created, `text` in pieces, completed.
pub fn reply_stream(pieces: &[&str]) -> Reply {
    let mut chunks = vec![sse(serde_json::json!({"type": "response.created", "response": {"id": "resp_test"}})).into_bytes()];
    chunks.extend(pieces.iter().map(|p| sse(serde_json::json!({"type": "response.output_text.delta", "delta": p})).into_bytes()));
    chunks.push(sse(serde_json::json!({"type": "response.output_text.done", "text": pieces.concat()})).into_bytes());
    chunks.push(sse(completed(pieces.concat().as_str(), 10, 5)).into_bytes());
    chunks.push(b"data: [DONE]\n\n".to_vec());
    stream(chunks, After::End)
}

pub fn completed(text: &str, input: u64, output: u64) -> serde_json::Value {
    serde_json::json!({"type": "response.completed", "response": {
        "id": "resp_test",
        "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}],
        "usage": {"input_tokens": input, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": output, "output_tokens_details": {"reasoning_tokens": 0}},
    }})
}

/// A function call as a finished reply carries it, in the `workspace` namespace.
pub fn call(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"type": "function_call", "id": format!("fc_{id}"), "call_id": id, "namespace": "workspace", "name": name, "arguments": arguments.to_string(), "status": "completed"})
}

/// A message as a finished reply carries it.
pub fn message(text: &str) -> serde_json::Value {
    serde_json::json!({"type": "message", "id": "msg_test", "role": "assistant", "status": "completed", "content": [{"type": "output_text", "text": text, "annotations": []}]})
}

/// Reasoning as a finished reply carries it when asked to seal it.
pub fn reasoning(sealed: &str) -> serde_json::Value {
    serde_json::json!({"type": "reasoning", "id": "rs_test", "summary": [], "encrypted_content": sealed})
}

/// The event that says a reply is whole, carrying everything it put out.
pub fn finished(output: &[serde_json::Value], input: u64, spent: u64) -> serde_json::Value {
    serde_json::json!({"type": "response.completed", "response": {
        "id": "resp_test",
        "output": output,
        "usage": {"input_tokens": input, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": spent, "output_tokens_details": {"reasoning_tokens": 0}},
    }})
}

/// The events a reply made of `output` arrives as, before the one that says
/// it is whole: each item begun, its text or arguments in pieces, the item done.
pub fn arriving(output: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let mut events = vec![serde_json::json!({"type": "response.created", "response": {"id": "resp_test"}})];
    for (index, item) in output.iter().enumerate() {
        let id = item["id"].as_str().unwrap_or("item");
        let mut begun = item.clone();
        let pieces = |text: &str| -> Vec<String> {
            let chars: Vec<char> = text.chars().collect();
            chars.chunks(chars.len().div_ceil(3).max(1)).map(|piece| piece.iter().collect()).collect()
        };
        match item["type"].as_str() {
            Some("function_call") => {
                begun["arguments"] = "".into();
                begun["status"] = "in_progress".into();
                events.push(serde_json::json!({"type": "response.output_item.added", "output_index": index, "item": begun}));
                for piece in pieces(item["arguments"].as_str().unwrap_or_default()) {
                    events.push(serde_json::json!({"type": "response.function_call_arguments.delta", "item_id": id, "output_index": index, "delta": piece}));
                }
                events.push(
                    serde_json::json!({"type": "response.function_call_arguments.done", "item_id": id, "output_index": index, "arguments": item["arguments"]}),
                );
            }
            Some("message") => {
                begun["content"] = serde_json::json!([]);
                events.push(serde_json::json!({"type": "response.output_item.added", "output_index": index, "item": begun}));
                for piece in pieces(item["content"][0]["text"].as_str().unwrap_or_default()) {
                    events.push(serde_json::json!({"type": "response.output_text.delta", "item_id": id, "output_index": index, "delta": piece}));
                }
            }
            _ => events.push(serde_json::json!({"type": "response.output_item.added", "output_index": index, "item": begun})),
        }
        events.push(serde_json::json!({"type": "response.output_item.done", "output_index": index, "item": item}));
    }
    events
}

/// A whole reply made of `output`, streamed the way OpenAI streams one, in a
/// few chunks cut wherever they fall.
pub fn output_stream(output: &[serde_json::Value]) -> Reply {
    let mut events = arriving(output);
    events.push(finished(output, 10, 5));
    let bytes: Vec<u8> = events.into_iter().flat_map(|event| sse(event).into_bytes()).chain(b"data: [DONE]\n\n".iter().copied()).collect();
    let cut = bytes.len().div_ceil(3);
    stream(bytes.chunks(cut).map(<[u8]>::to_vec).collect(), After::End)
}

/// What a model has been told its calls came to, by call id, read from a request.
pub fn results(request: &Recorded) -> Vec<(String, serde_json::Value)> {
    let body = request.json();
    let input = body["input"].as_array().cloned().unwrap_or_default();
    input.iter().filter(|item| item["type"] == "function_call_output").map(|item| (item["call_id"].as_str().unwrap().to_string(), output_of(item))).collect()
}

/// A tool result as the model was sent it: its JSON, whether it went as text or as text and pictures.
pub fn output_of(item: &serde_json::Value) -> serde_json::Value {
    let text = match &item["output"] {
        serde_json::Value::Array(parts) => parts.iter().find_map(|p| p["text"].as_str()).unwrap_or("{}").to_string(),
        other => other.as_str().unwrap_or("{}").to_string(),
    };
    serde_json::from_str(&text).unwrap()
}

/// A request the stand-in received.
#[derive(Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// When it had arrived whole.
    pub at: std::time::Instant,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn form(&self) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&self.body).map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// Something that answers a request by looking at it: a model, scripted.
type Mind = Arc<dyn Fn(&Recorded) -> Reply + Send + Sync>;

#[derive(Default)]
struct Routes {
    /// What each route answers: in turn, the last one for good.
    replies: HashMap<(String, String), VecDeque<Reply>>,
    /// Routes answered by looking at the request instead.
    minds: HashMap<(String, String), Mind>,
    requests: Vec<Recorded>,
}

/// The stand-in service: the token endpoint, signing keys, discovery, the
/// catalog and replies, answering whatever a test tells it to.
pub struct Fixture {
    base: String,
    routes: Arc<Mutex<Routes>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let routes: Arc<Mutex<Routes>> = Arc::default();
        let serving = routes.clone();
        let server = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                connections.spawn(serve(stream, serving.clone()));
            }
        });
        let fixture = Self { base, routes, server };
        fixture.on(
            "GET",
            "/.well-known/jwks.json",
            json(
                200,
                serde_json::json!({"keys": [
                    {"kty": "EC", "kid": "an-ec-key", "crv": "P-256", "x": "x", "y": "y"},
                    {"kty": "RSA", "kid": KID, "use": "sig", "alg": "RS256", "n": KEY_N, "e": "AQAB"},
                ]}),
            ),
        );
        fixture.on(
            "GET",
            "/.well-known/openid-configuration",
            json(
                200,
                serde_json::json!({
                    "issuer": ISSUER, "revocation_endpoint": format!("{}/api/accounts/oauth/revoke", fixture.base),
                }),
            ),
        );
        fixture
    }

    pub fn endpoints(&self) -> Endpoints {
        Endpoints::local(&self.base)
    }
    /// Where the stand-in listens, as `http://127.0.0.1:port`.
    pub fn endpoints_base(&self) -> String {
        self.base.clone()
    }
    pub fn http(&self) -> reqwest::Client {
        super::http_client(&self.endpoints())
    }

    /// Answer `method path` with `reply` from now on.
    pub fn on(&self, method: &str, path: &str, reply: Reply) {
        self.script(method, path, vec![reply]);
    }
    /// Answer `method path` with each reply in turn, and the last one after that.
    pub fn script(&self, method: &str, path: &str, replies: Vec<Reply>) {
        let mut routes = self.routes.lock().unwrap();
        routes.minds.remove(&(method.into(), path.into()));
        routes.replies.insert((method.into(), path.into()), replies.into());
    }
    /// Answer `method path` with whatever `mind` makes of each request: a
    /// stand-in for a model, which answers by what it has been sent.
    pub fn answer(&self, method: &str, path: &str, mind: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) {
        self.routes.lock().unwrap().minds.insert((method.into(), path.into()), Arc::new(mind));
    }
    pub fn requests(&self, method: &str, path: &str) -> Vec<Recorded> {
        self.routes.lock().unwrap().requests.iter().filter(|r| r.method == method && r.path == path).cloned().collect()
    }
    pub fn count(&self, method: &str, path: &str) -> usize {
        self.requests(method, path).len()
    }
    pub fn last(&self, method: &str, path: &str) -> Recorded {
        self.requests(method, path).pop().unwrap_or_else(|| panic!("no {method} {path} was made"))
    }

    /// A service that talks to this stand-in, keeping secrets in memory and
    /// its accounts file in a folder of its own.
    pub fn service(&self, name: &str) -> (Arc<Service>, Arc<MemoryStore>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("chat-chatgpt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(MemoryStore::default());
        (self.service_in(&dir, store.clone()), store, dir)
    }
    /// The same over a folder and store that already hold something, as after a restart.
    pub fn service_in(&self, dir: &std::path::Path, store: Arc<MemoryStore>) -> Arc<Service> {
        Arc::new(Service::new(self.endpoints(), store, Some(dir.to_path_buf())))
    }

    /// What the token endpoint answers for a sign-in by `subject` to `client`, granted `scopes`.
    pub fn grant(&self, client: &str, subject: &str, nonce: &str, scopes: &str, tag: &str) {
        self.on(
            "POST",
            "/api/accounts/oauth/token",
            json(
                200,
                serde_json::json!({
                    "access_token": format!("access-{tag}"), "refresh_token": format!("refresh-{tag}"), "token_type": "Bearer",
                    "id_token": sign(&claims(client, subject, nonce)), "expires_in": 3600, "scope": scopes,
                }),
            ),
        );
    }

    /// Sign `subject` in through the whole flow, as a browser and OpenAI
    /// would between them, and wait for it to settle.
    pub async fn sign_in(&self, service: &Arc<Service>, kind: SignInKind, client: &str, subject: &str, scopes: &str) {
        let visit = Visit::start(service, kind).await;
        self.grant(client, subject, &visit.nonce, scopes, subject);
        let returned = if visit.client_id == "dynamic_agent_client" { vec![("client_id", client)] } else { vec![] };
        visit.callback("the-code", &returned).await;
        settled(service).await;
    }

    /// Sign in a first account with plan use, and give it a model list.
    pub async fn signed_in(&self, name: &str) -> (Arc<Service>, Arc<MemoryStore>, PathBuf) {
        let (service, store, dir) = self.service(name);
        self.on(
            "GET",
            "/v1/models",
            json(
                200,
                serde_json::json!({"models": [
                    {"slug": "model-a", "display_name": "Model A", "visibility": "list", "context_window": 200000},
                    {"slug": "model-b", "display_name": "Model B", "visibility": "list"},
                ]}),
            ),
        );
        self.sign_in(&service, SignInKind::New, "oaiapp_1", "user-1", SCOPES).await;
        (service, store, dir)
    }
}

/// Wait for a sign-in or sign-out to finish and the model list to stop loading.
pub async fn settled(service: &Arc<Service>) {
    for _ in 0..500 {
        let snapshot = service.snapshot();
        let loading = snapshot.accounts.iter().any(|a| a.catalog == super::Catalog::Loading);
        if snapshot.signing_in.is_none() && !loading {
            // Background loads start a beat after what set them off.
            tokio::time::sleep(Duration::from_millis(30)).await;
            let snapshot = service.snapshot();
            if snapshot.signing_in.is_none() && !snapshot.accounts.iter().any(|a| a.catalog == super::Catalog::Loading) {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the service never settled");
}

/// The browser's side of a sign-in: where it was sent, and the way back.
pub struct Visit {
    pub url: url::Url,
    pub redirect: String,
    pub state: String,
    pub nonce: String,
    pub client_id: String,
}

impl Visit {
    pub async fn start(service: &Arc<Service>, kind: SignInKind) -> Self {
        let url = service.begin_sign_in(kind).await.unwrap().expect("the sign-in should start");
        Self::read(&url)
    }
    pub fn read(url: &str) -> Self {
        let url = url::Url::parse(url).unwrap();
        let get = |key: &str| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.to_string()).unwrap_or_default();
        Self { redirect: get("redirect_uri"), state: get("state"), nonce: get("nonce"), client_id: get("client_id"), url }
    }
    pub fn param(&self, key: &str) -> Option<String> {
        self.url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.to_string())
    }
    /// Come back with a code and this visit's state.
    pub async fn callback(&self, code: &str, more: &[(&str, &str)]) -> Option<u16> {
        let mut pairs = vec![("code", code), ("state", self.state.as_str())];
        pairs.extend_from_slice(more);
        self.get(&pairs).await
    }
    /// Come back with exactly these parameters; the status answered, if anyone did.
    pub async fn get(&self, pairs: &[(&str, &str)]) -> Option<u16> {
        let mut url = url::Url::parse(&self.redirect).unwrap();
        url.query_pairs_mut().extend_pairs(pairs);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        client.get(url).timeout(Duration::from_secs(5)).send().await.ok().map(|r| r.status().as_u16())
    }
}

async fn serve(mut stream: tokio::net::TcpStream, routes: Arc<Mutex<Routes>>) {
    let mut head = Vec::new();
    let mut buf = [0_u8; 8192];
    let split = loop {
        if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        match stream.read(&mut buf).await {
            Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
            _ => return,
        }
    };
    let mut body = head.split_off(split);
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default().to_string(), first.next().unwrap_or_default());
    let path = target.split('?').next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_lowercase(), v.trim().to_string())).collect();
    let length = headers.iter().find(|(n, _)| n == "content-length").and_then(|(_, v)| v.parse::<usize>().ok()).unwrap_or(0);
    while body.len() < length {
        match stream.read(&mut buf).await {
            Ok(n) if n > 0 => body.extend_from_slice(&buf[..n]),
            _ => return,
        }
    }
    let reply = {
        let mut routes = routes.lock().unwrap();
        let recorded = Recorded { method: method.clone(), path: path.clone(), headers, body, at: std::time::Instant::now() };
        routes.requests.push(recorded.clone());
        let route = (method, path);
        match routes.minds.get(&route).cloned() {
            Some(mind) => Some(mind(&recorded)),
            None => match routes.replies.get_mut(&route) {
                Some(replies) if replies.len() > 1 => replies.pop_front(),
                Some(replies) => replies.front().cloned(),
                None => None,
            },
        }
    };
    let reply = reply.unwrap_or_else(|| json(404, serde_json::json!({"error": {"code": "not_found", "message": "the stand-in has no such route"}})));
    tokio::time::sleep(reply.delay).await;
    let mut out = format!("HTTP/1.1 {} Status\r\nConnection: close\r\n", reply.status);
    for (name, value) in &reply.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    match reply.body {
        Body::Whole(body) => {
            out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
            let _ = stream.write_all(out.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        }
        Body::Stream(chunks, after) => {
            out.push_str("Transfer-Encoding: chunked\r\n\r\n");
            let _ = stream.write_all(out.as_bytes()).await;
            for chunk in chunks {
                let _ = stream.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).await;
                let _ = stream.write_all(&chunk).await;
                let _ = stream.write_all(b"\r\n").await;
                let _ = stream.flush().await;
                // Far enough apart to arrive as separate reads.
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            match after {
                After::End => {
                    let _ = stream.write_all(b"0\r\n\r\n").await;
                }
                After::Drop => return,
                After::Hang => std::future::pending::<()>().await,
            }
        }
    }
    let _ = stream.shutdown().await;
}
