//! OpenAI as an agent of Chat's own: the person signs in with ChatGPT in
//! their browser, lets Chat use their plan, and a thread then talks straight
//! to OpenAI's Responses API. No CLI is installed and no API key is used.
//!
//! The provider is called OpenAI wherever it is named. "ChatGPT" is how the
//! person signs in and whose plan pays: the two are different things, and
//! everything kept under the sign-in's name (the backend id `chatgpt`, the
//! Keychain service, the accounts file, the history tables, session ids)
//! stays as it is, so nobody is signed out by what the provider is called.
//!
//! This is "Sign in with ChatGPT" with plan usage, for a locally run app:
//! <https://developers.openai.com/siwc/token-sharing-open-source>.
//!
//! - `auth`: one sign-in attempt. A loopback listener, the browser URL, the
//!   code exchange and the ID token's checks.
//! - `credentials`: what is kept. Tokens in the Keychain, one item for each
//!   registration; the accounts and this installation's host id in a file.
//! - `api`: the model catalog and a streamed reply, with their errors.
//! - `service`: the accounts as the app sees them: signing in and out,
//!   switching, refreshing tokens, each account's models.
//! - `driver`: a thread's session. It takes the commands and sends the events
//!   an ACP agent's connection does, so the rest of the app can't tell.
//!
//! In a project the session works with Chat's own tools (`crate::native_tools`),
//! in Build or Plan mode. Without a project it is a conversation: no tools.
pub mod api;
pub mod auth;
pub mod credentials;
pub mod driver;
mod service;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

pub use api::{Item, Model, Speaker};
pub use driver::{HistoryStore, Open, Saved, connect};
pub use service::{Account, AccountStatus, Catalog, Notice, Service, SignInKind, Snapshot, Stage, shared};

/// The provider's name on a new agent list, and what its session calls itself.
pub const AGENT: &str = "OpenAI";
/// What earlier builds put the provider on the agent list as. An agent of
/// this backend still under one of these is renamed; one the person named
/// themselves is left alone.
pub const FORMER_AGENT_NAMES: [&str; 3] = ["ChatGPT", "ChatGPT (your plan)", "ChatGPT (native)"];
/// Who signs the ID token, compared exactly.
pub const ISSUER: &str = "https://auth.openai.com";
/// What the tokens are for, exactly: no trailing slash.
pub const RESOURCE: &str = "https://api.openai.com/v1";
/// The permission to spend the plan on requests. Signing in without it is
/// signing in only.
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
/// Everything asked for at sign-in: who it is, tokens that renew, plan use.
pub const SCOPES: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Where the person sees and manages what their plan has left.
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";
/// Stands in for a client id the first time, never after: authorizing with it
/// registers a client and the callback says which.
const REGISTRATION_CLIENT: &str = "dynamic_agent_client";
/// What the consent screen calls this app.
const AGENT_NAME: &str = "Chat";

/// Where each request goes. Fixed in the app; only tests point it elsewhere.
#[derive(Clone, Debug)]
pub struct Endpoints {
    authorize: String,
    token: String,
    discovery: String,
    jwks: String,
    /// Used when discovery can't be read.
    revoke: String,
    models: String,
    responses: String,
    /// Whether anything but HTTPS is refused, and discovery is held to the issuer.
    strict: bool,
}

impl Endpoints {
    pub fn production() -> Self {
        Self {
            authorize: format!("{ISSUER}/api/accounts/authorize"),
            token: format!("{ISSUER}/api/accounts/oauth/token"),
            discovery: format!("{ISSUER}/.well-known/openid-configuration"),
            jwks: format!("{ISSUER}/.well-known/jwks.json"),
            revoke: format!("{ISSUER}/api/accounts/oauth/revoke"),
            models: format!("{RESOURCE}/models"),
            responses: format!("{RESOURCE}/responses"),
            strict: true,
        }
    }

    /// A stand-in service on this machine, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn local(base: &str) -> Self {
        Self {
            authorize: format!("{base}/api/accounts/authorize"),
            token: format!("{base}/api/accounts/oauth/token"),
            discovery: format!("{base}/.well-known/openid-configuration"),
            jwks: format!("{base}/.well-known/jwks.json"),
            revoke: format!("{base}/fallback/revoke"),
            models: format!("{base}/v1/models"),
            responses: format!("{base}/v1/responses"),
            strict: false,
        }
    }
}

/// The client every request goes through. It follows no redirect, so a token
/// is only ever sent where it was meant to go.
pub(crate) fn http_client(endpoints: &Endpoints) -> reqwest::Client {
    // iroh builds reqwest without a TLS provider of its own; ring is the one
    // already compiled in. Whoever installs it first wins, which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(endpoints.strict)
        .connect_timeout(std::time::Duration::from_secs(15))
        .user_agent(concat!("Chat/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("an HTTP client")
}

/// The threads the provider's networking runs on. The app's own executor has
/// no I/O driver or timers, which `reqwest` and the callback listener need.
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("chatgpt").enable_all().build().expect("could not start the ChatGPT runtime")
    })
}

pub(crate) fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Read a response's body, up to `limit` bytes: an error page is never worth more.
pub(crate) async fn read_bounded(mut response: reqwest::Response, limit: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let room = limit - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if body.len() >= limit {
            break;
        }
    }
    body
}

/// What a failed request can say of itself without its URL, which may carry
/// parameters that shouldn't be shown or logged.
pub(crate) fn network_error(error: reqwest::Error) -> String {
    let error = error.without_url();
    if error.is_timeout() {
        "the request timed out".into()
    } else if error.is_connect() {
        "couldn't connect".into()
    } else {
        // The source says why (DNS, TLS, reset) and names no URL.
        std::error::Error::source(&error).map_or_else(|| error.to_string(), |source| source.to_string())
    }
}
