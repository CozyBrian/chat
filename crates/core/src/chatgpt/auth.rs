//! One sign-in attempt, from the browser to verified tokens.
//!
//! 1. A listener is bound on `127.0.0.1`, on whatever port is free, before
//!    anything else: the callback address names the port.
//! 2. The browser is sent to OpenAI with a fresh state, nonce and PKCE
//!    challenge. Nothing asks for a password here, and no browser is embedded.
//! 3. The callback is taken once, and only with the state it was sent out
//!    with. Its code is exchanged along with the PKCE verifier.
//! 4. The ID token is verified against OpenAI's published keys before
//!    anything is believed or kept.
use super::{AGENT_NAME, Endpoints, ISSUER, REGISTRATION_CLIENT, RESOURCE, SCOPES, network_error, read_bounded};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{TryRngCore, rngs::OsRng};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The one path a callback is taken on. Later sign-ins may land on another
/// port, never another path.
pub const CALLBACK_PATH: &str = "/auth/callback";
/// How long the browser is waited for.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// 32 random bytes, as text that can go in a URL.
pub fn random_token() -> anyhow::Result<String> {
    let mut bytes = [0_u8; 32];
    OsRng.try_fill_bytes(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The PKCE challenge for a verifier (RFC 7636, S256): the hash of the
/// verifier's text as sent, not of the bytes it was made from.
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A new identity for this installation: a random UUID as a URN, one of the
/// forms OpenAI takes. It says nothing about the person or the machine.
pub fn new_host_id() -> anyhow::Result<String> {
    let mut b = [0_u8; 16];
    OsRng.try_fill_bytes(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    Ok(format!("urn:uuid:{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
}

/// A short random name of Chat's own, for a profile or a session.
pub fn local_id() -> anyhow::Result<String> {
    let mut bytes = [0_u8; 12];
    OsRng.try_fill_bytes(&mut bytes)?;
    Ok(hex::encode(bytes))
}

/// Who is being authorized.
#[derive(Clone, Debug, PartialEq)]
pub enum Intent {
    /// A new registration: OpenAI issues a client id and returns it.
    Register,
    /// An account signed in to before, by the client id it was issued.
    Reauthorize {
        client_id: String,
        /// The account's email, to preselect it.
        login_hint: Option<String>,
        /// Its last ID token, which skips the account chooser. May be expired.
        id_token_hint: Option<String>,
        /// Ask for consent again: only when the person asked to turn plan use on.
        consent: bool,
    },
}

impl Intent {
    /// The client id already known for this attempt, if any.
    pub fn client_id(&self) -> Option<&str> {
        match self {
            Intent::Register => None,
            Intent::Reauthorize { client_id, .. } => Some(client_id),
        }
    }
}

/// What one attempt keeps to itself until it's over. None of it is saved.
pub struct Attempt {
    /// Where to send the browser.
    pub url: String,
    pub redirect: String,
    pub state: String,
    pub nonce: String,
    pub verifier: String,
    pub intent: Intent,
    listener: std::net::TcpListener,
}

impl Attempt {
    /// Bind the callback listener and work out the browser URL. The browser
    /// is opened after this, by the caller.
    pub fn prepare(endpoints: &Endpoints, host_id: &str, intent: Intent) -> anyhow::Result<Self> {
        // This interface and no other: not every address, and not `localhost`.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let redirect = format!("http://127.0.0.1:{}{CALLBACK_PATH}", listener.local_addr()?.port());
        let (state, nonce, verifier) = (random_token()?, random_token()?, random_token()?);
        let url = authorize_url(endpoints, host_id, &redirect, &state, &nonce, &challenge(&verifier), &intent)?;
        Ok(Self { url: url.into(), redirect, state, nonce, verifier, intent, listener })
    }

    /// Wait for the browser to come back. The listener is gone once this
    /// returns or is dropped, so a callback can't be played twice.
    pub async fn callback(&mut self) -> std::io::Result<Callback> {
        let listener = tokio::net::TcpListener::from_std(self.listener.try_clone()?)?;
        receive(&listener, &self.state).await
    }
}

/// The URL the browser is sent to. Every value is encoded once, here.
pub fn authorize_url(
    endpoints: &Endpoints,
    host_id: &str,
    redirect: &str,
    state: &str,
    nonce: &str,
    challenge: &str,
    intent: &Intent,
) -> anyhow::Result<url::Url> {
    let mut url = url::Url::parse(&endpoints.authorize)?;
    {
        let mut query = url.query_pairs_mut();
        match intent {
            Intent::Register => {
                query.append_pair("client_id", REGISTRATION_CLIENT).append_pair("agent_name_hint", AGENT_NAME);
            }
            Intent::Reauthorize { client_id, .. } => {
                query.append_pair("client_id", client_id);
            }
        }
        query.append_pair("ext_agent_host_id", host_id);
        if let Intent::Reauthorize { login_hint, id_token_hint, consent, .. } = intent {
            if let Some(hint) = id_token_hint {
                query.append_pair("id_token_hint", hint);
            }
            if let Some(email) = login_hint {
                query.append_pair("login_hint", email);
            }
            if *consent {
                query.append_pair("prompt", "consent");
            }
        }
        query
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect)
            .append_pair("scope", SCOPES)
            .append_pair("resource", RESOURCE)
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", challenge);
    }
    Ok(url)
}

/// What the browser brought back, once its state checked out.
#[derive(Clone, Debug, PartialEq)]
pub enum Callback {
    /// A code to exchange, and the client id issued if this registered one.
    Code { code: String, client_id: Option<String> },
    /// The person said no.
    Denied,
    /// OpenAI reported an error; this is its code.
    Failed(String),
}

/// What to make of one request to the listener.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Not the callback: a favicon, a probe. Answered and forgotten.
    Other,
    /// The callback path, but not from this attempt or not well formed.
    /// Refused without acting on it; the real one may still come.
    Refused,
    Callback(Callback),
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Read a request line's method and target against the state this attempt
/// sent out. State is checked before a code or an error is looked at.
pub fn read_request(method: &str, target: &str, state: &str) -> Request {
    if method != "GET" {
        return Request::Other;
    }
    let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{target}")) else { return Request::Other };
    if url.path() != CALLBACK_PATH {
        return Request::Other;
    }
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for (key, value) in url.query_pairs() {
        // One of each, or it isn't trusted to mean what it says.
        if matches!(&*key, "code" | "state" | "client_id" | "error") && seen.insert(key.to_string(), value.to_string()).is_some() {
            return Request::Refused;
        }
    }
    if !seen.get("state").is_some_and(|got| same(got, state)) {
        return Request::Refused;
    }
    if let Some(error) = seen.get("error") {
        return Request::Callback(if error == "access_denied" {
            Callback::Denied
        } else {
            // Only what an error code can be made of; never a description.
            Callback::Failed(error.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect())
        });
    }
    match seen.remove("code").filter(|code| !code.is_empty()) {
        Some(code) => Request::Callback(Callback::Code { code, client_id: seen.remove("client_id").filter(|id| !id.is_empty()) }),
        None => Request::Callback(Callback::Failed("missing_code".into())),
    }
}

/// Serve the listener until this attempt's callback arrives, answering
/// everything else on the way. Connections are answered side by side: a
/// browser opens spare ones that say nothing, and the callback mustn't wait
/// behind them.
async fn receive(listener: &tokio::net::TcpListener, state: &str) -> std::io::Result<Callback> {
    use futures::StreamExt;
    let mut answering = futures::stream::FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, peer) = accepted?;
                if peer.ip().is_loopback() {
                    answering.push(answer(stream, state));
                }
            }
            Some(callback) = answering.next(), if !answering.is_empty() => {
                if let Some(callback) = callback {
                    return Ok(callback);
                }
            }
        }
    }
}

/// Answer one connection; the callback, if that is what it brought. Nothing
/// a request says is echoed or logged.
async fn answer(mut stream: tokio::net::TcpStream, state: &str) -> Option<Callback> {
    {
        let (method, target) = tokio::time::timeout(Duration::from_secs(10), request_line(&mut stream)).await.ok()??;
        let (status, body, callback) = match read_request(&method, &target, state) {
            Request::Other => ("404 Not Found", page("Nothing here", "This address only finishes signing in to Chat."), None),
            Request::Refused => ("400 Bad Request", page("This sign-in link isn't valid", "Return to Chat and start signing in again."), None),
            Request::Callback(Callback::Code { code, client_id }) => {
                ("200 OK", page("Return to Chat to finish", "Chat is checking your sign-in. You can close this tab."), Some(Callback::Code { code, client_id }))
            }
            Request::Callback(Callback::Denied) => {
                ("200 OK", page("Sign-in cancelled", "Nothing was connected. You can close this tab and return to Chat."), Some(Callback::Denied))
            }
            Request::Callback(failed) => {
                ("400 Bad Request", page("Sign-in didn't finish", "Return to Chat to see what went wrong and try again."), Some(failed))
            }
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
             Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
             Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        })
        .await;
        callback
    }
}

/// The method and target of an HTTP request, read no further than its head.
async fn request_line(stream: &mut tokio::net::TcpStream) -> Option<(String, String)> {
    let mut head = Vec::new();
    let mut buf = [0_u8; 2048];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 || head.len() + n > 16 * 1024 {
            return None;
        }
        head.extend_from_slice(&buf[..n]);
    }
    let line = head.split(|b| *b == b'\r').next()?;
    let mut parts = std::str::from_utf8(line).ok()?.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    (version.starts_with("HTTP/1.") && target.starts_with('/')).then(|| (method.to_string(), target.to_string()))
}

/// A page with nothing loaded from anywhere, and nothing of the request in it.
fn page(title: &str, text: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Chat</title>\
         <style>body{{font:15px -apple-system,system-ui,sans-serif;margin:18vh auto;max-width:26em;padding:0 1.5em;\
         color:#1d1d1f;background:#fbfbfd}}h1{{font-size:20px}}p{{color:#6e6e73;line-height:1.5}}\
         @media(prefers-color-scheme:dark){{body{{color:#f5f5f7;background:#1c1c1e}}p{{color:#a1a1a6}}}}</style></head>\
         <body><h1>{title}</h1><p>{text}</p></body></html>"
    )
}

/// What the token endpoint returns. Secrets: never printed.
#[derive(Deserialize)]
pub struct TokenResponse {
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    /// Seconds from now.
    #[serde(default)]
    pub expires_in: Option<i64>,
    /// What was granted, separated by spaces.
    #[serde(default)]
    pub scope: Option<String>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse").field("expires_in", &self.expires_in).finish_non_exhaustive()
    }
}

impl TokenResponse {
    /// The scopes granted, split on any whitespace. None told means none granted.
    pub fn scopes(&self) -> Option<Vec<String>> {
        self.scope.as_ref().map(|s| s.split_whitespace().map(str::to_string).collect())
    }
    /// When the access token expires, given when it arrived. An hour, as
    /// documented, when the response doesn't say.
    pub fn expires_at(&self, received: i64) -> i64 {
        received + self.expires_in.filter(|s| *s > 0).unwrap_or(3600)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OAuthError {
    /// The endpoint said no, with this error code.
    Rejected { status: u16, code: String },
    /// It couldn't be reached or is having trouble: nothing is known to be wrong.
    Transient(String),
    /// It answered with something that isn't a token response.
    Malformed,
}

impl OAuthError {
    /// The refresh token is spent, expired or revoked: asking again won't help.
    pub fn refresh_is_dead(&self) -> bool {
        const DEAD: [&str; 6] =
            ["invalid_grant", "invalid_refresh_token", "token_expired", "refresh_token_expired", "refresh_token_invalidated", "refresh_token_reused"];
        matches!(self, OAuthError::Rejected { code, .. } if DEAD.contains(&code.as_str()))
    }
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OAuthError::Rejected { status, code } if code.is_empty() => write!(f, "OpenAI refused the request (HTTP {status})"),
            OAuthError::Rejected { status, code } => write!(f, "OpenAI refused the request ({code}, HTTP {status})"),
            OAuthError::Transient(why) => write!(f, "OpenAI couldn't be reached ({why})"),
            OAuthError::Malformed => write!(f, "OpenAI's answer couldn't be read"),
        }
    }
}

/// An OAuth error's code: `{"error": "invalid_grant"}`, or OpenAI's own
/// `{"error": {"code": …}}`.
fn error_code(body: &[u8]) -> String {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let error = &value["error"];
    let code = error.as_str().or_else(|| error["code"].as_str()).or_else(|| error["type"].as_str()).unwrap_or_default();
    code.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect()
}

/// POST a form to the token endpoint. No client secret, no Basic auth, no API key.
async fn token_request(http: &reqwest::Client, url: &str, form: &[(&str, &str)]) -> Result<TokenResponse, OAuthError> {
    let sent = http.post(url).header("Accept", "application/json").form(form).timeout(REQUEST_TIMEOUT).send().await;
    let response = sent.map_err(|e| OAuthError::Transient(network_error(e)))?;
    let status = response.status();
    // An error is read as one before anything is taken for tokens.
    if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(OAuthError::Transient(format!("HTTP {}", status.as_u16())));
    }
    let body = read_bounded(response, 256 * 1024).await;
    if !status.is_success() {
        return Err(OAuthError::Rejected { status: status.as_u16(), code: error_code(&body) });
    }
    serde_json::from_slice(&body).map_err(|_| OAuthError::Malformed)
}

/// Trade the callback's code for tokens, with the verifier only this attempt has.
pub async fn exchange(
    http: &reqwest::Client,
    endpoints: &Endpoints,
    client_id: &str,
    code: &str,
    verifier: &str,
    redirect: &str,
) -> Result<TokenResponse, OAuthError> {
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect),
        ("resource", RESOURCE),
    ];
    token_request(http, &endpoints.token, &form).await
}

/// Renew an access token. No scope is sent, which keeps what was granted.
pub async fn refresh(http: &reqwest::Client, endpoints: &Endpoints, client_id: &str, refresh_token: &str) -> Result<TokenResponse, OAuthError> {
    let form = [("grant_type", "refresh_token"), ("client_id", client_id), ("refresh_token", refresh_token), ("resource", RESOURCE)];
    token_request(http, &endpoints.token, &form).await
}

/// Where tokens are revoked: what OpenAI's discovery document says, as long
/// as that is on OpenAI's own origin; the documented address otherwise.
async fn revocation_endpoint(http: &reqwest::Client, endpoints: &Endpoints) -> String {
    let found = async {
        let response = http.get(&endpoints.discovery).timeout(Duration::from_secs(5)).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let document: serde_json::Value = serde_json::from_slice(&read_bounded(response, 256 * 1024).await).ok()?;
        let found = url::Url::parse(document["revocation_endpoint"].as_str()?).ok()?;
        let trusted = url::Url::parse(if endpoints.strict { ISSUER } else { &endpoints.discovery }).ok()?;
        (found.origin() == trusted.origin()).then(|| found.to_string())
    };
    found.await.unwrap_or_else(|| endpoints.revoke.clone())
}

/// Tell OpenAI the refresh token is done with. An empty 200 is success, also
/// for a token that was already dead. Signing out waits on this, so it gives
/// up quickly.
pub async fn revoke(http: &reqwest::Client, endpoints: &Endpoints, client_id: &str, refresh_token: &str) -> Result<(), String> {
    let url = revocation_endpoint(http, endpoints).await;
    let form = [("token", refresh_token), ("token_type_hint", "refresh_token"), ("client_id", client_id)];
    let sent = http.post(&url).form(&form).timeout(Duration::from_secs(8)).send().await;
    match sent {
        Ok(response) if response.status().is_success() => Ok(()),
        Ok(response) => Err(format!("HTTP {}", response.status().as_u16())),
        Err(e) => Err(network_error(e)),
    }
}

/// Who an ID token says signed in, once every check has passed.
#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    /// The account's identity. An email is only a hint for showing.
    pub subject: String,
    pub email: Option<String>,
    pub name: Option<String>,
}

/// OpenAI's signing keys, kept between sign-ins.
#[derive(Default)]
pub struct Jwks {
    /// Each key's id, modulus and exponent.
    keys: tokio::sync::Mutex<Vec<(String, String, String)>>,
}

impl Jwks {
    /// The RSA key with this id. One not known yet is looked for once, at
    /// the fixed address: never at one a token names.
    async fn key(&self, http: &reqwest::Client, endpoints: &Endpoints, kid: &str) -> Result<jsonwebtoken::DecodingKey, String> {
        let mut keys = self.keys.lock().await;
        if !keys.iter().any(|(id, ..)| id == kid) {
            let sent = http.get(&endpoints.jwks).header("Accept", "application/json").timeout(Duration::from_secs(15)).send().await;
            let response = sent.map_err(|e| format!("OpenAI's signing keys couldn't be fetched ({})", network_error(e)))?;
            if !response.status().is_success() {
                return Err(format!("OpenAI's signing keys couldn't be fetched (HTTP {})", response.status().as_u16()));
            }
            let set: serde_json::Value = serde_json::from_slice(&read_bounded(response, 512 * 1024).await).unwrap_or_default();
            let text = |key: &serde_json::Value, field: &str| key[field].as_str().map(str::to_string);
            *keys = set["keys"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|key| key["kty"] == "RSA" && key["use"].as_str().is_none_or(|u| u == "sig"))
                .filter_map(|key| Some((text(key, "kid")?, text(key, "n")?, text(key, "e")?)))
                .collect();
        }
        let (_, n, e) = keys.iter().find(|(id, ..)| id == kid).ok_or("The ID token was signed with a key OpenAI doesn't publish.")?;
        jsonwebtoken::DecodingKey::from_rsa_components(n, e).map_err(|_| "OpenAI's signing key couldn't be read.".to_string())
    }
}

#[derive(Deserialize)]
struct Claims {
    #[serde(default)]
    sub: Option<String>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    aud: serde_json::Value,
    #[serde(default)]
    azp: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// Check an ID token the way OpenID Connect asks: signed by OpenAI with the
/// one algorithm allowed, issued by it, for this client, unexpired, for a
/// subject, and answering this attempt's nonce. Reading its payload without
/// all of that proves nothing.
pub async fn verify_id_token(
    http: &reqwest::Client,
    endpoints: &Endpoints,
    jwks: &Jwks,
    token: &str,
    client_id: &str,
    nonce: &str,
) -> Result<Identity, String> {
    use jsonwebtoken::{Algorithm, Validation};
    let header = jsonwebtoken::decode_header(token).map_err(|_| "The ID token couldn't be read.")?;
    if header.alg != Algorithm::RS256 {
        return Err("The ID token is signed with an algorithm Chat doesn't accept.".into());
    }
    let kid = header.kid.ok_or("The ID token doesn't say which key signed it.")?;
    let key = jwks.key(http, endpoints, &kid).await?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.validate_nbf = true;
    validation.leeway = 60;
    let claims = jsonwebtoken::decode::<Claims>(token, &key, &validation)
        .map_err(|e| {
            use jsonwebtoken::errors::ErrorKind::*;
            match e.kind() {
                InvalidSignature => "The ID token's signature doesn't match OpenAI's key.",
                InvalidIssuer => "The ID token wasn't issued by OpenAI.",
                InvalidAudience => "The ID token was issued for a different app registration.",
                ExpiredSignature => "The ID token has expired.",
                ImmatureSignature => "The ID token isn't valid yet. Check this Mac's clock.",
                MissingRequiredClaim(_) => "The ID token is missing a required claim.",
                _ => "The ID token couldn't be verified.",
            }
        })?
        .claims;
    // With more than one audience the token must say which party it was
    // issued to, and a party named must be this client.
    let audiences = claims.aud.as_array().map_or(1, Vec::len);
    if audiences > 1 && claims.azp.is_none() || claims.azp.as_deref().is_some_and(|azp| azp != client_id) {
        return Err("The ID token was issued to a different app registration.".into());
    }
    let subject = claims.sub.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or("The ID token names no account.")?;
    if !claims.nonce.is_some_and(|got| same(&got, nonce)) {
        return Err("The ID token doesn't belong to this sign-in attempt.".into());
    }
    let filled = |text: Option<String>| text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    Ok(Identity { subject, email: filled(claims.email), name: filled(claims.name) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chatgpt::testing::{self, Fixture};

    const HOST: &str = "urn:uuid:11111111-2222-4333-8444-555555555555";

    fn query(url: &url::Url) -> Vec<(String, String)> {
        url.query_pairs().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn pkce_matches_rfc_7636_appendix_b() {
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn every_attempt_has_its_own_state_nonce_and_verifier() {
        let endpoints = Endpoints::production();
        let a = Attempt::prepare(&endpoints, HOST, Intent::Register).unwrap();
        let b = Attempt::prepare(&endpoints, HOST, Intent::Register).unwrap();
        let secrets = [&a.state, &a.nonce, &a.verifier, &b.state, &b.nonce, &b.verifier];
        let distinct: std::collections::HashSet<_> = secrets.iter().collect();
        assert_eq!(distinct.len(), 6);
        // 32 random bytes each, and the verifier never rides in the URL.
        assert!(secrets.iter().all(|s| s.len() == 43));
        assert!(!a.url.contains(&a.verifier));
        assert!(a.url.contains(&challenge(&a.verifier)));
        // The listener was bound first: the redirect names its real port, on
        // 127.0.0.1 and the one path.
        let port = a.listener.local_addr().unwrap().port();
        assert_eq!(a.redirect, format!("http://127.0.0.1:{port}/auth/callback"));
        assert!(a.listener.local_addr().unwrap().ip().is_loopback());
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
        assert_ne!(new_host_id().unwrap(), new_host_id().unwrap());
        assert!(new_host_id().unwrap().starts_with("urn:uuid:"));
    }

    #[test]
    fn the_first_sign_in_registers_and_a_later_one_names_its_client() {
        let endpoints = Endpoints::production();
        let url = authorize_url(&endpoints, HOST, "http://127.0.0.1:54321/auth/callback", "st ate", "non&ce", "chal", &Intent::Register).unwrap();
        assert!(url.as_str().starts_with("https://auth.openai.com/api/accounts/authorize?"));
        let expected = [
            ("client_id", "dynamic_agent_client"),
            ("agent_name_hint", "Chat"),
            ("ext_agent_host_id", HOST),
            ("response_type", "code"),
            ("redirect_uri", "http://127.0.0.1:54321/auth/callback"),
            ("scope", "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"),
            ("resource", "https://api.openai.com/v1"),
            ("state", "st ate"),
            ("nonce", "non&ce"),
            ("code_challenge_method", "S256"),
            ("code_challenge", "chal"),
        ];
        assert_eq!(query(&url), expected.map(|(k, v)| (k.to_string(), v.to_string())));
        // Encoded once: the raw text has no bare separator from a value.
        assert!(url.as_str().contains("nonce=non%26ce") && url.as_str().contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A54321%2Fauth%2Fcallback"));

        let again = Intent::Reauthorize { client_id: "oaiapp_7".into(), login_hint: Some("a@example.com".into()), id_token_hint: None, consent: false };
        let pairs = query(&authorize_url(&endpoints, HOST, "http://127.0.0.1:1/auth/callback", "s", "n", "c", &again).unwrap());
        let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!((get("client_id"), get("login_hint"), get("ext_agent_host_id")), (Some("oaiapp_7"), Some("a@example.com"), Some(HOST)));
        // No new registration, and consent isn't forced on a routine sign-in.
        assert_eq!((get("agent_name_hint"), get("prompt"), get("force_reconsent")), (None, None, None));

        let enable = Intent::Reauthorize { client_id: "oaiapp_7".into(), login_hint: None, id_token_hint: Some("old.id.token".into()), consent: true };
        let pairs = query(&authorize_url(&endpoints, HOST, "http://127.0.0.1:1/auth/callback", "s", "n", "c", &enable).unwrap());
        let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!((get("prompt"), get("id_token_hint"), get("force_reconsent")), (Some("consent"), Some("old.id.token"), None));
    }

    #[test]
    fn a_callback_counts_only_with_this_attempts_state() {
        let ok = |target: &str| read_request("GET", target, "good");
        assert_eq!(
            ok("/auth/callback?code=abc&state=good&client_id=oaiapp_1&scope=openid"),
            Request::Callback(Callback::Code { code: "abc".into(), client_id: Some("oaiapp_1".into()) })
        );
        assert_eq!(ok("/auth/callback?code=abc&state=good"), Request::Callback(Callback::Code { code: "abc".into(), client_id: None }));
        // The browser asks for other things; they aren't the callback.
        assert_eq!(ok("/favicon.ico"), Request::Other);
        assert_eq!(ok("/callback?code=abc&state=good"), Request::Other);
        assert_eq!(ok("/auth/callback/extra?code=abc&state=good"), Request::Other);
        assert_eq!(read_request("POST", "/auth/callback?code=abc&state=good", "good"), Request::Other);
        // Wrong or missing state: never acted on, whether it brings a code or an error.
        assert_eq!(ok("/auth/callback?code=abc&state=bad"), Request::Refused);
        assert_eq!(ok("/auth/callback?code=abc"), Request::Refused);
        assert_eq!(ok("/auth/callback?error=access_denied&state=bad"), Request::Refused);
        assert_eq!(ok("/auth/callback?error=access_denied"), Request::Refused);
        // Said twice, a parameter isn't trusted.
        assert_eq!(ok("/auth/callback?code=abc&code=xyz&state=good"), Request::Refused);
        assert_eq!(ok("/auth/callback?code=abc&state=good&state=good"), Request::Refused);
        assert_eq!(ok("/auth/callback?code=abc&state=good&client_id=a&client_id=b"), Request::Refused);
        assert_eq!(ok("/auth/callback?error=a&error=access_denied&state=good"), Request::Refused);
        // With the right state: a refusal, an error by its code alone, a missing code.
        assert_eq!(ok("/auth/callback?error=access_denied&state=good"), Request::Callback(Callback::Denied));
        assert_eq!(
            ok("/auth/callback?error=server_error&error_description=%3Cscript%3E&state=good"),
            Request::Callback(Callback::Failed("server_error".into()))
        );
        assert_eq!(ok("/auth/callback?state=good"), Request::Callback(Callback::Failed("missing_code".into())));
        assert_eq!(ok("/auth/callback?code=&state=good"), Request::Callback(Callback::Failed("missing_code".into())));
    }

    /// GET a path from the attempt's listener, as a browser would.
    async fn get(port: u16, target: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }

    #[tokio::test]
    async fn the_listener_answers_strays_takes_the_callback_once_and_echoes_nothing() {
        let mut attempt = Attempt::prepare(&Endpoints::production(), HOST, Intent::Register).unwrap();
        let port = attempt.listener.local_addr().unwrap().port();
        let state = attempt.state.clone();
        let browser = tokio::spawn(async move {
            let favicon = get(port, "/favicon.ico").await;
            let forged = get(port, "/auth/callback?code=stolen-code&state=wrong").await;
            let real = get(port, &format!("/auth/callback?code=real-code&state={state}&client_id=oaiapp_9")).await;
            (favicon, forged, real)
        });
        let callback = attempt.callback().await.unwrap();
        assert_eq!(callback, Callback::Code { code: "real-code".into(), client_id: Some("oaiapp_9".into()) });
        let (favicon, forged, real) = browser.await.unwrap();
        assert!(favicon.starts_with("HTTP/1.1 404"), "{favicon}");
        assert!(forged.starts_with("HTTP/1.1 400"), "{forged}");
        assert!(real.starts_with("HTTP/1.1 200") && real.contains("Return to Chat to finish"), "{real}");
        for response in [&favicon, &forged, &real] {
            assert!(response.contains("Cache-Control: no-store") && response.contains("Referrer-Policy: no-referrer"), "{response}");
            assert!(!response.contains("code") && !response.contains("oaiapp_9") && !response.contains("http"), "{response}");
        }
        // The attempt over, its listener is gone: the callback can't be played again.
        drop(attempt);
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());
    }

    #[tokio::test]
    async fn a_connection_that_says_nothing_does_not_hold_up_the_callback() {
        let mut attempt = Attempt::prepare(&Endpoints::production(), HOST, Intent::Register).unwrap();
        let port = attempt.listener.local_addr().unwrap().port();
        let state = attempt.state.clone();
        let browser = tokio::spawn(async move {
            // A browser's spare connections: opened first, and never used.
            let idle = (tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap(), tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap());
            tokio::time::sleep(Duration::from_millis(50)).await;
            let answered = get(port, &format!("/auth/callback?error=access_denied&state={state}")).await;
            (idle, answered)
        });
        let began = std::time::Instant::now();
        assert_eq!(attempt.callback().await.unwrap(), Callback::Denied);
        assert!(began.elapsed() < Duration::from_secs(2), "the callback waited behind an idle connection");
        assert!(browser.await.unwrap().1.contains("Sign-in cancelled"));
    }

    #[tokio::test]
    async fn an_id_token_passes_only_with_every_check() {
        let fixture = Fixture::start().await;
        let (http, endpoints) = (fixture.http(), fixture.endpoints());
        let verify = |token: String| {
            let (http, endpoints) = (http.clone(), endpoints.clone());
            async move { verify_id_token(&http, &endpoints, &Jwks::default(), &token, "oaiapp_1", "the-nonce").await }
        };
        let good = testing::claims("oaiapp_1", "user-1", "the-nonce");
        let identity = verify(testing::sign(&good)).await.unwrap();
        assert_eq!(identity, Identity { subject: "user-1".into(), email: Some("user@example.com".into()), name: Some("A User".into()) });

        let change = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut claims = good.clone();
            edit(&mut claims);
            claims
        };
        let now = crate::chatgpt::now_secs();
        let bad: Vec<(&str, String)> = vec![
            ("issuer", testing::sign(&change(&|c| c["iss"] = "https://auth.example.com".into()))),
            ("audience", testing::sign(&change(&|c| c["aud"] = "oaiapp_other".into()))),
            ("expiry", testing::sign(&change(&|c| c["exp"] = (now - 600).into()))),
            ("no expiry", testing::sign(&change(&|c| drop(c.as_object_mut().unwrap().remove("exp"))))),
            ("not yet valid", testing::sign(&change(&|c| c["nbf"] = (now + 600).into()))),
            ("subject", testing::sign(&change(&|c| c["sub"] = "  ".into()))),
            ("no subject", testing::sign(&change(&|c| drop(c.as_object_mut().unwrap().remove("sub"))))),
            ("nonce", testing::sign(&change(&|c| c["nonce"] = "another-attempt".into()))),
            ("no nonce", testing::sign(&change(&|c| drop(c.as_object_mut().unwrap().remove("nonce"))))),
            ("authorized party", testing::sign(&change(&|c| c["azp"] = "oaiapp_other".into()))),
            ("many audiences, no party", testing::sign(&change(&|c| c["aud"] = serde_json::json!(["oaiapp_1", "someone-else"])))),
            ("signature", testing::sign_with(&good, testing::OTHER_KEY_DER, testing::KID)),
            ("unknown key", testing::sign_with(&good, testing::KEY_DER, "a-key-nobody-published")),
            ("algorithm", testing::unsigned(&good)),
            ("shared-secret algorithm", testing::hmac_signed(&good)),
            ("tampered", {
                let token = testing::sign(&good);
                let mut parts: Vec<&str> = token.split('.').collect();
                let forged = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&change(&|c| c["sub"] = "user-2".into())).unwrap());
                parts[1] = &forged;
                parts.join(".")
            }),
            ("not a token", "nonsense".into()),
        ];
        for (what, token) in bad {
            assert!(verify(token).await.is_err(), "an ID token with a bad {what} passed");
        }
        // Several audiences are fine when the token says it was issued to this client.
        let multi = change(&|c| {
            c["aud"] = serde_json::json!(["oaiapp_1", "someone-else"]);
            c["azp"] = "oaiapp_1".into();
        });
        assert!(verify(testing::sign(&multi)).await.is_ok());
    }

    #[tokio::test]
    async fn signing_keys_are_kept_and_fetched_again_once_for_a_new_key_id() {
        let fixture = Fixture::start().await;
        let (http, endpoints, jwks) = (fixture.http(), fixture.endpoints(), Jwks::default());
        let token = testing::sign(&testing::claims("oaiapp_1", "user-1", "n"));
        for _ in 0..3 {
            verify_id_token(&http, &endpoints, &jwks, &token, "oaiapp_1", "n").await.unwrap();
        }
        assert_eq!(fixture.count("GET", "/.well-known/jwks.json"), 1, "known keys aren't fetched again");
        let unknown = testing::sign_with(&testing::claims("oaiapp_1", "user-1", "n"), testing::KEY_DER, "rotated");
        assert!(verify_id_token(&http, &endpoints, &jwks, &unknown, "oaiapp_1", "n").await.is_err());
        assert_eq!(fixture.count("GET", "/.well-known/jwks.json"), 2, "an unfamiliar key id is looked for once");
    }

    #[tokio::test]
    async fn the_exchange_sends_the_form_the_token_endpoint_expects_and_reads_errors_first() {
        let fixture = Fixture::start().await;
        let (http, endpoints) = (fixture.http(), fixture.endpoints());
        fixture.on(
            "POST",
            "/api/accounts/oauth/token",
            testing::json(
                200,
                serde_json::json!({
                    "access_token": "at", "refresh_token": "rt", "id_token": "it", "expires_in": 3600, "token_type": "Bearer",
                    "scope": "openid  profile\tchatgpt.tokens.use.direct",
                }),
            ),
        );
        let tokens = exchange(&http, &endpoints, "oaiapp_1", "the-code", "the-verifier", "http://127.0.0.1:5/auth/callback").await.unwrap();
        assert_eq!(tokens.scopes().unwrap(), ["openid", "profile", "chatgpt.tokens.use.direct"]);
        assert_eq!(tokens.expires_at(100), 3700);
        assert!(!format!("{tokens:?}").contains("at"), "tokens aren't printed");
        let request = fixture.last("POST", "/api/accounts/oauth/token");
        assert_eq!(request.header("content-type"), Some("application/x-www-form-urlencoded"));
        assert_eq!(request.header("authorization"), None);
        assert_eq!(
            request.form(),
            [
                ("grant_type", "authorization_code"),
                ("client_id", "oaiapp_1"),
                ("code", "the-code"),
                ("code_verifier", "the-verifier"),
                ("redirect_uri", "http://127.0.0.1:5/auth/callback"),
                ("resource", "https://api.openai.com/v1"),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
        );

        fixture.on("POST", "/api/accounts/oauth/token", testing::json(400, serde_json::json!({"error": "invalid_grant", "error_description": "used"})));
        let rejected = exchange(&http, &endpoints, "oaiapp_1", "c", "v", "r").await.unwrap_err();
        assert_eq!(rejected, OAuthError::Rejected { status: 400, code: "invalid_grant".into() });
        assert!(rejected.refresh_is_dead());
        fixture.on("POST", "/api/accounts/oauth/token", testing::json(401, serde_json::json!({"error": {"code": "invalid_client", "message": "no"}})));
        let rejected = refresh(&http, &endpoints, "oaiapp_1", "rt").await.unwrap_err();
        assert_eq!(rejected, OAuthError::Rejected { status: 401, code: "invalid_client".into() });
        assert!(!rejected.refresh_is_dead());
        assert_eq!(
            fixture.last("POST", "/api/accounts/oauth/token").form(),
            [("grant_type", "refresh_token"), ("client_id", "oaiapp_1"), ("refresh_token", "rt"), ("resource", "https://api.openai.com/v1")]
                .map(|(k, v)| (k.to_string(), v.to_string())),
            "no scope is sent on a refresh"
        );
        // Trouble at OpenAI's end is not a rejection.
        fixture.on("POST", "/api/accounts/oauth/token", testing::json(503, serde_json::json!({"error": "invalid_grant"})));
        assert!(matches!(refresh(&http, &endpoints, "oaiapp_1", "rt").await, Err(OAuthError::Transient(_))));
        // A 200 with an error in it isn't tokens either: it has none.
        fixture.on("POST", "/api/accounts/oauth/token", testing::text(200, "<html>oops</html>"));
        assert_eq!(refresh(&http, &endpoints, "oaiapp_1", "rt").await.unwrap_err(), OAuthError::Malformed);
    }

    #[tokio::test]
    async fn revoking_uses_the_discovered_endpoint_when_it_is_on_the_same_origin() {
        let fixture = Fixture::start().await;
        let (http, endpoints) = (fixture.http(), fixture.endpoints());
        fixture.on("POST", "/api/accounts/oauth/revoke", testing::text(200, ""));
        revoke(&http, &endpoints, "oaiapp_1", "rt").await.unwrap();
        assert_eq!(
            fixture.last("POST", "/api/accounts/oauth/revoke").form(),
            [("token", "rt"), ("token_type_hint", "refresh_token"), ("client_id", "oaiapp_1")].map(|(k, v)| (k.to_string(), v.to_string()))
        );
        // A discovery document pointing somewhere else isn't followed.
        fixture.on("GET", "/.well-known/openid-configuration", testing::json(200, serde_json::json!({"revocation_endpoint": "http://203.0.113.9/revoke"})));
        fixture.on("POST", "/fallback/revoke", testing::text(200, ""));
        revoke(&http, &endpoints, "oaiapp_1", "rt2").await.unwrap();
        assert_eq!(fixture.count("POST", "/fallback/revoke"), 1);
        fixture.on("POST", "/fallback/revoke", testing::text(500, ""));
        assert!(revoke(&http, &endpoints, "oaiapp_1", "rt3").await.is_err());
    }
}
