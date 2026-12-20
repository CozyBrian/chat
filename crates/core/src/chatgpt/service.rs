//! The ChatGPT accounts as the app sees them: who is signed in, which one
//! requests go under, and what each may use.
//!
//! One of these serves every window and thread. The interface reads a
//! [`Snapshot`], which holds no token, and asks for things to be done;
//! sessions ask for an access token when they need one. All of it runs on
//! the provider's own runtime, off the interface's thread: the network, the
//! callback listener, and the Keychain, which can block on the person.
use super::{
    Endpoints, ISSUER, PLAN_SCOPE,
    api::{self, Model, Problem},
    auth::{self, Attempt, Callback, Intent, OAuthError},
    credentials::{Link, Profile, Registry, SecretError, SecretStore, Tokens, Vault},
    now_secs, runtime,
};
use futures::channel::{mpsc, oneshot};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// How long a model list is used before it is asked for again.
const CATALOG_AGE: Duration = Duration::from_secs(10 * 60);

/// What a sign-in is for.
#[derive(Clone, Debug, PartialEq)]
pub enum SignInKind {
    /// A new registration: the first account, or another one.
    New,
    /// Sign in again to an account already here, by its profile id.
    Reconnect(String),
    /// Sign in again and ask for consent, to turn plan use on.
    EnablePlan(String),
}

/// How far a sign-in has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The browser has it.
    Authorizing,
    /// Trading the code for tokens.
    Exchanging,
    /// Checking the ID token.
    Verifying,
    /// Writing to the Keychain. Past cancelling.
    Saving,
}

/// Something to tell the person about the last thing that was tried.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub text: String,
    pub error: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountStatus {
    /// Signed in, plan use granted.
    Connected,
    /// Signed in, but plan use wasn't granted: no requests can be made.
    PlanDisabled,
    /// Its tokens stopped working.
    NeedsReconnect,
    SignedOut,
}

/// An account's models, as far as they're known.
#[derive(Clone, Debug, PartialEq)]
pub enum Catalog {
    /// Not asked for yet.
    Idle,
    Loading,
    Ready(Vec<Model>),
    /// Asked, and the account has none.
    Empty,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub id: String,
    /// Its email, or failing that its name.
    pub label: String,
    pub status: AccountStatus,
    /// The one requests are made under.
    pub active: bool,
    pub catalog: Catalog,
}

/// Everything the interface shows. No tokens, no client ids.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// Whether there's a credential store to keep a sign-in in at all.
    pub available: bool,
    pub accounts: Vec<Account>,
    pub signing_in: Option<Stage>,
    pub notice: Option<Notice>,
    /// The person hasn't yet been told that requests use their plan.
    pub plan_notice: bool,
}

impl Snapshot {
    pub fn active(&self) -> Option<&Account> {
        self.accounts.iter().find(|a| a.active)
    }
}

/// Why there's no access token to be had.
#[derive(Clone, Debug, PartialEq)]
pub enum AuthError {
    /// No account, or the person signed out of it.
    SignedOut,
    /// The account's tokens are spent; it has to be signed in to again.
    NeedsReconnect,
    /// Signed in, without leave to use the plan.
    PlanDisabled,
    /// The tokens are there but the Keychain won't give them up.
    Keychain(String),
    /// Something passing: the sign-in stands.
    Trouble(String),
}

impl AuthError {
    pub fn text(&self) -> String {
        match self {
            AuthError::SignedOut => "You're not signed in to ChatGPT.".into(),
            AuthError::NeedsReconnect => "This ChatGPT sign-in has expired or was revoked. Reconnect it in Settings → OpenAI.".into(),
            AuthError::PlanDisabled => {
                "ChatGPT plan usage isn't enabled for this account, so Chat can't send requests with it. Enable it in Settings → OpenAI.".into()
            }
            AuthError::Keychain(why) => format!("Chat couldn't read your ChatGPT sign-in: {why}. Unlock the Keychain or allow access, then try again."),
            AuthError::Trouble(why) => why.clone(),
        }
    }
}

struct Pending {
    id: u64,
    stage: Stage,
    cancel: Arc<tokio::sync::Notify>,
}

enum Listed {
    Loading,
    Ready(Arc<Vec<Model>>, Instant),
    Failed(String),
}

#[derive(Default)]
struct State {
    registry: Registry,
    attempt: Option<Pending>,
    attempts: u64,
    notice: Option<Notice>,
    catalogs: HashMap<String, Listed>,
    /// Counts each account's sign-outs, so what was asked before one isn't
    /// kept after it.
    epochs: HashMap<String, u64>,
}

/// How a sign-in ended without signing anyone in.
enum Stop {
    Cancelled,
    Denied,
    TimedOut,
    Failed(String),
}

pub struct Service {
    endpoints: Endpoints,
    http: reqwest::Client,
    vault: Arc<Vault>,
    /// Where the accounts file is; nowhere in a test that keeps none.
    path: Option<PathBuf>,
    jwks: auth::Jwks,
    /// How long a sign-in waits for the browser, in milliseconds.
    patience: std::sync::atomic::AtomicU64,
    state: Mutex<State>,
    /// One model list is fetched at a time for an account.
    listing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    changed: tokio::sync::watch::Sender<u64>,
    watchers: Mutex<Vec<mpsc::UnboundedSender<()>>>,
}

/// The one service the app uses, opened on first use.
pub fn shared() -> Arc<Service> {
    static SHARED: std::sync::OnceLock<Arc<Service>> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| Arc::new(Service::open())).clone()
}

impl Service {
    /// The real thing: OpenAI's endpoints, the Keychain, the accounts file
    /// beside the settings. Opening it reads no secret.
    pub fn open() -> Self {
        Self::new(Endpoints::production(), super::credentials::system_store(), crate::settings::dir())
    }

    pub(crate) fn new(endpoints: Endpoints, secrets: Arc<dyn SecretStore>, dir: Option<PathBuf>) -> Self {
        let path = dir.as_ref().map(|d| d.join("chatgpt.json"));
        let registry = path.as_deref().map(Registry::load).unwrap_or_default();
        Self {
            http: super::http_client(&endpoints),
            endpoints,
            vault: Arc::new(Vault::new(secrets, dir)),
            path,
            jwks: Default::default(),
            patience: (auth::SIGN_IN_TIMEOUT.as_millis() as u64).into(),
            state: Mutex::new(State { registry, ..Default::default() }),
            listing: Mutex::default(),
            changed: tokio::sync::watch::channel(0).0,
            watchers: Mutex::default(),
        }
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }
    pub(crate) fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    // ── What the interface reads ────────────────────────────────────────────

    pub fn snapshot(&self) -> Snapshot {
        let state = self.state.lock().unwrap();
        let active = state.registry.active.as_deref();
        let accounts = state
            .registry
            .profiles
            .iter()
            .map(|p| Account {
                id: p.id.clone(),
                label: p.label(),
                status: match p.link {
                    Link::Connected if p.has_plan() => AccountStatus::Connected,
                    Link::Connected => AccountStatus::PlanDisabled,
                    Link::NeedsReconnect => AccountStatus::NeedsReconnect,
                    Link::SignedOut => AccountStatus::SignedOut,
                },
                active: active == Some(p.id.as_str()),
                catalog: match state.catalogs.get(&p.id) {
                    None => Catalog::Idle,
                    Some(Listed::Loading) => Catalog::Loading,
                    Some(Listed::Ready(models, _)) if models.is_empty() => Catalog::Empty,
                    Some(Listed::Ready(models, _)) => Catalog::Ready(models.to_vec()),
                    Some(Listed::Failed(why)) => Catalog::Failed(why.clone()),
                },
            })
            .collect();
        Snapshot {
            available: self.vault.available(),
            accounts,
            signing_in: state.attempt.as_ref().map(|a| a.stage),
            notice: state.notice.clone(),
            plan_notice: !state.registry.plan_notice_seen && state.registry.profiles.iter().any(Profile::usable),
        }
    }

    /// A ping each time the snapshot may have changed, to redraw on.
    pub fn watch(&self) -> mpsc::UnboundedReceiver<()> {
        let (tx, rx) = mpsc::unbounded();
        self.watchers.lock().unwrap().push(tx);
        rx
    }

    /// The same, for sessions: a count that goes up.
    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn touch(&self) {
        self.changed.send_modify(|n| *n += 1);
        self.watchers.lock().unwrap().retain(|w| w.unbounded_send(()).is_ok());
    }

    fn save(&self, state: &State) {
        if let Some(path) = &self.path
            && let Err(e) = state.registry.save(path)
        {
            eprintln!("chat: couldn't save the ChatGPT accounts file: {e}");
        }
    }

    fn note(&self, text: impl Into<String>, error: bool) {
        self.state.lock().unwrap().notice = Some(Notice { text: text.into(), error });
        self.touch();
    }

    pub fn dismiss_notice(&self) {
        self.state.lock().unwrap().notice = None;
        self.touch();
    }

    /// The person has read that requests use their plan.
    pub fn acknowledge_plan_notice(&self) {
        let mut state = self.state.lock().unwrap();
        state.registry.plan_notice_seen = true;
        self.save(&state);
        drop(state);
        self.touch();
    }

    /// Whether the person has been told that reading a project and running
    /// commands in it sends what is read and printed to their account.
    pub fn tools_notice_seen(&self) -> bool {
        self.state.lock().unwrap().registry.tools_notice_seen
    }

    /// The person has read that, and said to go on.
    pub fn acknowledge_tools_notice(&self) {
        let mut state = self.state.lock().unwrap();
        state.registry.tools_notice_seen = true;
        self.save(&state);
        drop(state);
        self.touch();
    }

    // ── Accounts ────────────────────────────────────────────────────────────

    /// The account requests go under, signed in or not.
    pub fn active_profile(&self) -> Option<Profile> {
        self.state.lock().unwrap().registry.active_profile().cloned()
    }

    pub fn profile(&self, id: &str) -> Option<Profile> {
        self.state.lock().unwrap().registry.profile(id).cloned()
    }

    /// `id`'s profile if requests can be made under it, and why not otherwise.
    fn usable(&self, id: &str) -> Result<Profile, AuthError> {
        let profile = self.profile(id).ok_or(AuthError::SignedOut)?;
        match profile.link {
            Link::SignedOut => Err(AuthError::SignedOut),
            Link::NeedsReconnect => Err(AuthError::NeedsReconnect),
            Link::Connected if !profile.has_plan() => Err(AuthError::PlanDisabled),
            Link::Connected => Ok(profile),
        }
    }

    /// Make requests under another account from now on. Each account's
    /// models are its own: nothing of the last one's carries over.
    pub fn use_account(self: &Arc<Self>, id: &str) {
        {
            let mut state = self.state.lock().unwrap();
            if state.registry.profile(id).is_none() || state.registry.active.as_deref() == Some(id) {
                return;
            }
            state.registry.active = Some(id.to_string());
            state.notice = None;
            self.save(&state);
        }
        self.touch();
        self.load_models(id, false);
    }

    /// Note the model last picked under an account, to start on next time.
    pub(crate) fn remember_model(&self, id: &str, slug: &str) {
        let mut state = self.state.lock().unwrap();
        if let Some(profile) = state.registry.profile_mut(id)
            && profile.model.as_deref() != Some(slug)
        {
            profile.model = Some(slug.to_string());
            self.save(&state);
        }
    }

    fn epoch(&self, id: &str) -> u64 {
        self.state.lock().unwrap().epochs.get(id).copied().unwrap_or(0)
    }

    // ── Signing in ──────────────────────────────────────────────────────────

    /// Start a sign-in. The answer is the address to open in the person's
    /// browser, once the callback listener is up; the rest shows in the
    /// snapshot. A sign-in changes nothing until it has wholly succeeded.
    pub fn begin_sign_in(self: &Arc<Self>, kind: SignInKind) -> oneshot::Receiver<Result<String, String>> {
        let (ready, url) = oneshot::channel();
        runtime().spawn(self.clone().sign_in(kind, ready));
        url
    }

    /// Call off the sign-in under way. Its listener closes, and nothing it
    /// has learned is kept. Too late once it is being saved.
    pub fn cancel_sign_in(&self) {
        let mut state = self.state.lock().unwrap();
        if state.attempt.as_ref().is_some_and(|a| a.stage != Stage::Saving)
            && let Some(attempt) = state.attempt.take()
        {
            attempt.cancel.notify_one();
            drop(state);
            self.touch();
        }
    }

    async fn sign_in(self: Arc<Self>, kind: SignInKind, ready: oneshot::Sender<Result<String, String>>) {
        let (id, mut attempt, cancel) = match self.prepare(&kind).await {
            Ok(prepared) => prepared,
            Err(why) => {
                self.note(why.clone(), true);
                let _ = ready.send(Err(why));
                return;
            }
        };
        // The listener is bound; now the browser may go.
        let _ = ready.send(Ok(attempt.url.clone()));
        let patience = Duration::from_millis(self.patience.load(std::sync::atomic::Ordering::Relaxed));
        let stopped = tokio::select! {
            _ = cancel.notified() => Some(Stop::Cancelled),
            done = tokio::time::timeout(patience, self.complete(id, &mut attempt, &kind)) => match done {
                Ok(Ok(())) => None,
                Ok(Err(stop)) => Some(stop),
                Err(_) => Some(Stop::TimedOut),
            },
        };
        // Over either way: the listener goes with the attempt.
        drop(attempt);
        let Some(stop) = stopped else { return };
        let mut state = self.state.lock().unwrap();
        // Still this attempt's to end: not one already called off, nor one
        // whose saving finished after the wait for it gave up.
        if state.attempt.as_ref().is_some_and(|a| a.id == id) {
            state.attempt = None;
            state.notice = match stop {
                Stop::Cancelled => None,
                Stop::Denied => Some(Notice { text: "Sign-in was cancelled in the browser. Nothing was changed.".into(), error: false }),
                Stop::TimedOut => Some(Notice { text: "Sign-in wasn't finished in time, so it was called off. Nothing was changed.".into(), error: true }),
                Stop::Failed(why) => Some(Notice { text: why, error: true }),
            };
        }
        drop(state);
        self.touch();
    }

    /// Everything before the browser: this installation's host id, saved
    /// before it is ever sent, who is being signed in, and the listener.
    async fn prepare(self: &Arc<Self>, kind: &SignInKind) -> Result<(u64, Attempt, Arc<tokio::sync::Notify>), String> {
        if !self.vault.available() {
            return Err("ChatGPT sign-in needs a secure place to keep it, and Chat only has one on macOS (the Keychain).".into());
        }
        let (host_id, returning) = {
            let mut state = self.state.lock().unwrap();
            if state.attempt.is_some() {
                return Err("A ChatGPT sign-in is already under way. Finish it in your browser, or cancel it first.".into());
            }
            if state.registry.host_id.is_empty() {
                state.registry.host_id = auth::new_host_id().map_err(|e| e.to_string())?;
                if let Some(path) = &self.path {
                    state.registry.save(path).map_err(|e| format!("Chat couldn't save its ChatGPT settings ({e}), so it didn't start signing in."))?;
                }
            }
            let returning = match kind {
                // A client issued in an attempt that then failed is tried again, not registered twice.
                SignInKind::New => state.registry.pending_client.clone().map(|client| (client, None, None)),
                SignInKind::Reconnect(id) | SignInKind::EnablePlan(id) => {
                    let profile = state.registry.profile(id).ok_or("That ChatGPT account is no longer in Chat.")?;
                    Some((profile.client_id.clone(), profile.email.clone(), Some(profile.id.clone())))
                }
            };
            (state.registry.host_id.clone(), returning)
        };
        let intent = match returning {
            None => Intent::Register,
            Some((client_id, login_hint, profile)) => {
                // The last ID token names the account, when one is still kept. Not worth failing over.
                let id_token_hint = match profile {
                    Some(id) => self.read(&id).await.ok().flatten().and_then(|t| t.id),
                    None => None,
                };
                Intent::Reauthorize { client_id, login_hint, id_token_hint, consent: matches!(kind, SignInKind::EnablePlan(_)) }
            }
        };
        let attempt = Attempt::prepare(&self.endpoints, &host_id, intent).map_err(|e| format!("Chat couldn't start listening for the browser ({e})."))?;
        let cancel = Arc::new(tokio::sync::Notify::new());
        let mut state = self.state.lock().unwrap();
        if state.attempt.is_some() {
            return Err("A ChatGPT sign-in is already under way. Finish it in your browser, or cancel it first.".into());
        }
        state.attempts += 1;
        let id = state.attempts;
        state.attempt = Some(Pending { id, stage: Stage::Authorizing, cancel: cancel.clone() });
        state.notice = None;
        drop(state);
        self.touch();
        Ok((id, attempt, cancel))
    }

    /// Move the attempt on a stage, unless it has been called off.
    fn stage(&self, id: u64, stage: Stage) -> Result<(), Stop> {
        let mut state = self.state.lock().unwrap();
        match &mut state.attempt {
            Some(attempt) if attempt.id == id => attempt.stage = stage,
            _ => return Err(Stop::Cancelled),
        }
        drop(state);
        self.touch();
        Ok(())
    }

    /// From the callback to a saved account. Each step can stop it, and
    /// until the last one nothing has been changed.
    async fn complete(self: &Arc<Self>, id: u64, attempt: &mut Attempt, kind: &SignInKind) -> Result<(), Stop> {
        let callback = attempt.callback().await.map_err(|e| Stop::Failed(format!("Chat stopped listening for the browser ({e}).")))?;
        let (code, returned) = match callback {
            Callback::Code { code, client_id } => (code, client_id),
            Callback::Denied => return Err(Stop::Denied),
            Callback::Failed(code) => return Err(Stop::Failed(format!("ChatGPT couldn't finish signing in ({code}). Nothing was changed."))),
        };
        // A first sign-in is told its client id; a later one already has it
        // and takes no other.
        let client_id = match (attempt.intent.client_id(), returned) {
            (Some(saved), Some(returned)) if returned != saved => {
                return Err(Stop::Failed("ChatGPT answered for a different app registration than this account's. Nothing was changed.".into()));
            }
            (Some(saved), _) => saved.to_string(),
            (None, Some(issued)) => issued,
            (None, None) => return Err(Stop::Failed("ChatGPT didn't finish registering Chat: no client ID came back. Try again.".into())),
        };
        self.stage(id, Stage::Exchanging)?;
        let received = now_secs();
        let exchanged = auth::exchange(&self.http, &self.endpoints, &client_id, &code, &attempt.verifier, &attempt.redirect).await;
        let tokens = match exchanged {
            Ok(tokens) => tokens,
            Err(error) => {
                // The code is spent. A client id just issued is kept for the next try.
                if attempt.intent == Intent::Register {
                    let mut state = self.state.lock().unwrap();
                    state.registry.pending_client = Some(client_id);
                    self.save(&state);
                }
                let again = if matches!(error, OAuthError::Rejected { .. }) { " Start signing in again." } else { " Try again in a moment." };
                return Err(Stop::Failed(format!("Signing in to ChatGPT didn't finish: {error}.{again}")));
            }
        };
        self.stage(id, Stage::Verifying)?;
        let filled = |text: Option<String>| text.filter(|t| !t.trim().is_empty());
        let scopes = tokens.scopes().unwrap_or_default();
        let expires_at = tokens.expires_at(received);
        let Some(id_token) = filled(tokens.id_token) else {
            return Err(Stop::Failed("ChatGPT's answer had no ID token, so Chat can't tell who signed in. Nothing was changed.".into()));
        };
        let identity = auth::verify_id_token(&self.http, &self.endpoints, &self.jwks, &id_token, &client_id, &attempt.nonce)
            .await
            .map_err(|why| Stop::Failed(format!("Chat couldn't verify the sign-in: {why} Nothing was changed.")))?;
        // A returning sign-in has to be the account it was for. The subject
        // says who; an email only looks like it does.
        let existing = {
            let state = self.state.lock().unwrap();
            match kind {
                SignInKind::Reconnect(profile) | SignInKind::EnablePlan(profile) => match state.registry.profile(profile) {
                    Some(profile) => Some(profile.clone()),
                    None => return Err(Stop::Failed("That ChatGPT account was removed from Chat while signing in.".into())),
                },
                SignInKind::New => state.registry.profiles.iter().find(|p| p.client_id == client_id).cloned(),
            }
        };
        if let Some(existing) = &existing
            && (existing.issuer != ISSUER || existing.subject != identity.subject || existing.client_id != client_id)
        {
            return Err(Stop::Failed(
                "You signed in to a different ChatGPT account than the one being reconnected, so nothing was changed. \
                 To use that account too, choose Add account."
                    .into(),
            ));
        }
        let Some(access) = filled(tokens.access_token) else {
            return Err(Stop::Failed("ChatGPT's answer had no access token. Nothing was changed.".into()));
        };
        let refresh = filled(tokens.refresh_token).unwrap_or_default();
        let plan = scopes.iter().any(|s| s == PLAN_SCOPE);
        if plan && refresh.is_empty() {
            return Err(Stop::Failed("ChatGPT granted plan usage but nothing to renew it with, so the connection couldn't be kept. Try again.".into()));
        }
        let profile = Profile {
            id: match &existing {
                Some(existing) => existing.id.clone(),
                None => auth::local_id().map_err(|e| Stop::Failed(e.to_string()))?,
            },
            client_id: client_id.clone(),
            issuer: ISSUER.into(),
            subject: identity.subject.clone(),
            email: identity.email,
            name: identity.name,
            scopes: scopes.clone(),
            link: Link::Connected,
            model: existing.and_then(|p| p.model),
        };
        let tokens = Tokens { access, refresh, id: Some(id_token), expires_at, scopes, issuer: ISSUER.into(), subject: identity.subject, client_id };
        // From here it can't be called off, and it finishes even if nobody
        // waits for it: the tokens and the account are saved as one.
        self.stage(id, Stage::Saving)?;
        let this = self.clone();
        let saved = tokio::task::spawn_blocking(move || this.commit(id, profile, tokens)).await;
        match saved {
            Ok(Ok(())) => Ok(()),
            Ok(Err(why)) => Err(Stop::Failed(why)),
            Err(_) => Err(Stop::Failed("Chat couldn't save the sign-in.".into())),
        }
    }

    /// Keep a verified sign-in: its tokens first, then the account, then
    /// make it the one in use. A Keychain that won't take the tokens ends it
    /// with nothing kept anywhere else.
    fn commit(self: &Arc<Self>, attempt: u64, profile: Profile, tokens: Tokens) -> Result<(), String> {
        self.vault.write(&profile.id, &tokens).map_err(|e| format!("Chat couldn't save your ChatGPT sign-in: {e}. Nothing was changed."))?;
        let (id, plan, label) = (profile.id.clone(), profile.has_plan(), profile.label());
        let mut state = self.state.lock().unwrap();
        match state.registry.profile_mut(&id) {
            Some(existing) => *existing = profile,
            None => state.registry.profiles.push(profile),
        }
        state.registry.active = Some(id.clone());
        state.registry.pending_client = None;
        state.catalogs.remove(&id);
        if state.attempt.as_ref().is_some_and(|a| a.id == attempt) {
            state.attempt = None;
        }
        state.notice = Some(if plan {
            Notice { text: format!("Connected {label}. OpenAI threads use this account's ChatGPT plan."), error: false }
        } else {
            Notice {
                text: format!("Signed in as {label}, but ChatGPT plan usage wasn't enabled, so Chat can't send requests with this account yet."),
                error: true,
            }
        });
        self.save(&state);
        drop(state);
        self.touch();
        if plan {
            self.load_models(&id, true);
        }
        Ok(())
    }

    // ── Signing out ─────────────────────────────────────────────────────────

    /// Sign out of an account: stop its work at once, tell OpenAI, and
    /// forget its tokens here whether or not OpenAI heard. The registration
    /// stays, to sign in to again; `forget` takes that too.
    pub fn sign_out(self: &Arc<Self>, id: &str, forget: bool) {
        runtime().spawn(self.clone().signing_out(id.to_string(), forget));
    }

    async fn signing_out(self: Arc<Self>, id: String, forget: bool) {
        let profile = {
            let mut state = self.state.lock().unwrap();
            let Some(profile) = state.registry.profile_mut(&id) else { return };
            // First, so nothing new starts and what runs is stopped.
            profile.link = Link::SignedOut;
            let profile = profile.clone();
            *state.epochs.entry(id.clone()).or_default() += 1;
            state.catalogs.remove(&id);
            state.notice = None;
            self.save(&state);
            profile
        };
        self.touch();
        // Behind any renewal under way: it may be holding a newer refresh
        // token, and that is the one to revoke. None can start after this.
        let lock = self.vault.lock(&id).await;
        let tokens = self.read(&id).await;
        let revoked = match &tokens {
            Ok(Some(tokens)) if !tokens.refresh.is_empty() => auth::revoke(&self.http, &self.endpoints, &profile.client_id, &tokens.refresh).await,
            Ok(_) => Ok(()),
            Err(e) => Err(e.to_string()),
        };
        let vault = self.vault.clone();
        let account = id.clone();
        let cleared = tokio::task::spawn_blocking(move || vault.clear(&account)).await.unwrap_or(Err(SecretError::Other("interrupted".into())));
        drop(lock);
        let label = profile.label();
        let mut state = self.state.lock().unwrap();
        if forget {
            state.registry.profiles.retain(|p| p.id != id);
            if state.registry.active.as_deref() == Some(id.as_str()) {
                state.registry.active = None;
            }
            self.save(&state);
        }
        let done = if forget { format!("Removed {label} from Chat") } else { format!("Signed out of {label}") };
        state.notice = Some(match (revoked, cleared) {
            (Ok(()), Ok(())) => Notice { text: format!("{done}."), error: false },
            (_, Err(e)) => {
                Notice { text: format!("{done}, but its saved sign-in couldn't be removed: {e}. Remove “Chat ChatGPT” in Keychain Access."), error: true }
            }
            (Err(why), Ok(())) => Notice {
                text: format!(
                    "{done} on this Mac, but OpenAI didn't confirm the sign-out ({why}). To be sure it's ended, disconnect Chat in ChatGPT's settings."
                ),
                error: true,
            },
        });
        drop(state);
        self.touch();
    }

    // ── Tokens ──────────────────────────────────────────────────────────────

    async fn read(&self, id: &str) -> Result<Option<Tokens>, SecretError> {
        let (vault, id) = (self.vault.clone(), id.to_string());
        tokio::task::spawn_blocking(move || vault.read(&id)).await.unwrap_or(Err(SecretError::Other("interrupted".into())))
    }

    /// The account's tokens are no use any more: forget them, keep the
    /// registration, and say it needs signing in to again.
    async fn needs_reconnect(&self, id: &str) {
        let (vault, account) = (self.vault.clone(), id.to_string());
        let _ = tokio::task::spawn_blocking(move || vault.clear(&account)).await;
        let mut state = self.state.lock().unwrap();
        if let Some(profile) = state.registry.profile_mut(id)
            && profile.link == Link::Connected
        {
            profile.link = Link::NeedsReconnect;
            state.catalogs.remove(id);
            self.save(&state);
        }
        drop(state);
        self.touch();
    }

    /// An access token for requests under `id`, renewed first if it is about
    /// to expire. The one way to get one: the catalog and replies both use it.
    pub async fn access_token(self: &Arc<Self>, id: &str) -> Result<String, AuthError> {
        self.token_to_the_end(id, None).await
    }

    /// The same, for after OpenAI refused `stale` as unauthorized: renewed
    /// once even though it didn't look expired. Not to be called in a loop.
    pub async fn renew(self: &Arc<Self>, id: &str, stale: &str) -> Result<String, AuthError> {
        self.token_to_the_end(id, Some(stale.to_string())).await
    }

    /// A renewal spends the refresh token the moment OpenAI hears of it, so
    /// one that has started is seen through and saved even if whoever asked
    /// stops waiting, as a cancelled turn does. Otherwise the new token would
    /// be lost and the account with it.
    async fn token_to_the_end(self: &Arc<Self>, id: &str, stale: Option<String>) -> Result<String, AuthError> {
        let (this, id) = (self.clone(), id.to_string());
        let renewing = runtime().spawn(async move { this.token(&id, stale.as_deref()).await });
        renewing.await.unwrap_or_else(|_| Err(AuthError::Trouble("Chat stopped while renewing the ChatGPT sign-in.".into())))
    }

    async fn token(&self, id: &str, stale: Option<&str>) -> Result<String, AuthError> {
        let profile = self.usable(id)?;
        let good = |t: &Tokens, profile: &Profile| t.belongs_to(profile) && t.fresh(now_secs()) && stale != Some(t.access.as_str());
        if let Some(tokens) = self.vault.cached(id).filter(|t| good(t, &profile)) {
            return Ok(tokens.access);
        }
        // One renewal at a time for an account, here and in any other
        // process using it. Everything is looked at again once it's our turn.
        let _lock = self.vault.lock(id).await;
        let profile = self.usable(id)?;
        let tokens = self.read(id).await.map_err(|e| match e {
            SecretError::Locked(_) | SecretError::Unavailable => AuthError::Keychain(e.to_string()),
            SecretError::Other(_) => AuthError::Trouble(format!("Chat couldn't read your ChatGPT sign-in: {e}.")),
        })?;
        let Some(tokens) = tokens.filter(|t| t.belongs_to(&profile)) else {
            self.needs_reconnect(id).await;
            return Err(AuthError::NeedsReconnect);
        };
        if good(&tokens, &profile) {
            return Ok(tokens.access);
        }
        if tokens.refresh.is_empty() {
            self.needs_reconnect(id).await;
            return Err(AuthError::NeedsReconnect);
        }
        let received = now_secs();
        match auth::refresh(&self.http, &self.endpoints, &profile.client_id, &tokens.refresh).await {
            Ok(new) => {
                let Some(access) = new.access_token.clone().filter(|t| !t.is_empty()) else {
                    return Err(AuthError::Trouble("Couldn't renew the ChatGPT sign-in: OpenAI's answer had no access token.".into()));
                };
                let renewed = Tokens {
                    access,
                    // The refresh token rotates; the one just used is spent.
                    refresh: new.refresh_token.clone().filter(|t| !t.is_empty()).unwrap_or(tokens.refresh),
                    expires_at: new.expires_at(received),
                    // Not asked for, scopes stay as granted; told, they're believed.
                    scopes: new.scopes().unwrap_or(tokens.scopes),
                    ..tokens
                };
                // Saved before the lock is let go, so whoever waits finds it.
                let (vault, account, kept) = (self.vault.clone(), id.to_string(), renewed.clone());
                let written = tokio::task::spawn_blocking(move || vault.write(&account, &kept)).await.unwrap_or(Err(SecretError::Other("interrupted".into())));
                if let Err(e) = written {
                    // The old refresh token is spent and the new one has nowhere to live.
                    // It is kept in memory, never written anywhere else: the sign-in
                    // lasts until Chat quits, and the person is told.
                    self.vault.hold(id, &renewed);
                    self.note(
                        format!("Chat couldn't save your renewed ChatGPT sign-in: {e}. It works until Chat quits; after that you'll need to reconnect."),
                        true,
                    );
                }
                {
                    let mut state = self.state.lock().unwrap();
                    if let Some(profile) = state.registry.profile_mut(id)
                        && profile.scopes != renewed.scopes
                    {
                        profile.scopes = renewed.scopes.clone();
                        self.save(&state);
                    }
                }
                // Signed out while this was renewing: it stays signed out.
                // The new tokens are in the vault only for sign-out to revoke and clear.
                self.usable(id)?;
                Ok(renewed.access)
            }
            Err(error) if error.refresh_is_dead() => {
                self.needs_reconnect(id).await;
                Err(AuthError::NeedsReconnect)
            }
            // Not being able to ask is not being signed out. A token with
            // some life left is still used.
            Err(OAuthError::Transient(_)) if stale.is_none() && !tokens.access.is_empty() && tokens.expires_at > now_secs() + 5 => Ok(tokens.access),
            Err(error) => Err(AuthError::Trouble(format!("Couldn't renew the ChatGPT sign-in: {error}. Your sign-in is kept; try again in a moment."))),
        }
    }

    // ── Models ──────────────────────────────────────────────────────────────

    /// The account's models as last fetched, if they were.
    pub fn cached_models(&self, id: &str) -> Option<Arc<Vec<Model>>> {
        match self.state.lock().unwrap().catalogs.get(id) {
            Some(Listed::Ready(models, _)) => Some(models.clone()),
            _ => None,
        }
    }

    /// Fetch an account's models in the background, for the snapshot.
    pub fn load_models(self: &Arc<Self>, id: &str, force: bool) {
        let (this, id) = (self.clone(), id.to_string());
        runtime().spawn(async move {
            let _ = this.models(&id, force).await;
        });
    }

    /// Load the active account's models if nothing has tried yet: for a
    /// page that is about to show them.
    pub fn ensure_models(self: &Arc<Self>) {
        let wanted = {
            let state = self.state.lock().unwrap();
            state.registry.active_profile().filter(|p| p.usable() && !state.catalogs.contains_key(&p.id)).map(|p| p.id.clone())
        };
        if let Some(id) = wanted {
            self.load_models(&id, false);
        }
    }

    /// The models `id` may use, from the account's own catalog: fetched if
    /// they aren't known, are old, or `force` says to ask again. A fetch
    /// runs to its end whoever stops waiting for it, so a list is never left
    /// reading as still loading.
    pub async fn models(self: &Arc<Self>, id: &str, force: bool) -> Result<Arc<Vec<Model>>, String> {
        let (this, id) = (self.clone(), id.to_string());
        let listing = runtime().spawn(async move { this.list_models(&id, force).await });
        listing.await.unwrap_or_else(|_| Err("Chat stopped while loading the models.".into()))
    }

    async fn list_models(self: &Arc<Self>, id: &str, force: bool) -> Result<Arc<Vec<Model>>, String> {
        let recent = |state: &State| match state.catalogs.get(id) {
            Some(Listed::Ready(models, at)) if at.elapsed() < CATALOG_AGE => Some(models.clone()),
            _ => None,
        };
        if !force && let Some(models) = recent(&self.state.lock().unwrap()) {
            return Ok(models);
        }
        let turn = self.listing.lock().unwrap().entry(id.to_string()).or_default().clone();
        let _turn = turn.lock().await;
        // Whoever went first may have just fetched them.
        if !force && let Some(models) = recent(&self.state.lock().unwrap()) {
            return Ok(models);
        }
        let epoch = self.epoch(id);
        if let Err(e) = self.usable(id) {
            return Err(e.text());
        }
        {
            let mut state = self.state.lock().unwrap();
            if !matches!(state.catalogs.get(id), Some(Listed::Ready(..))) {
                state.catalogs.insert(id.to_string(), Listed::Loading);
            }
        }
        self.touch();
        let fetched = self.fetch_models(id).await;
        let mut state = self.state.lock().unwrap();
        // Signed out meanwhile: what came back belongs to a session that's over.
        if state.epochs.get(id).copied().unwrap_or(0) != epoch || !state.registry.profile(id).is_some_and(Profile::usable) {
            state.catalogs.remove(id);
            return Err(AuthError::SignedOut.text());
        }
        let result = match fetched {
            Ok(models) => {
                let models = Arc::new(models);
                state.catalogs.insert(id.to_string(), Listed::Ready(models.clone(), Instant::now()));
                Ok(models)
            }
            Err(why) => {
                state.catalogs.insert(id.to_string(), Listed::Failed(why.clone()));
                Err(why)
            }
        };
        drop(state);
        self.touch();
        result
    }

    async fn fetch_models(self: &Arc<Self>, id: &str) -> Result<Vec<Model>, String> {
        let access = self.access_token(id).await.map_err(|e| e.text())?;
        match api::models(&self.http, &self.endpoints, &access).await {
            // A token refused though it looked good is renewed once.
            Err(error) if error.problem() == Problem::Unauthorized => {
                let access = self.renew(id, &access).await.map_err(|e| e.text())?;
                api::models(&self.http, &self.endpoints, &access).await.map_err(|e| e.text())
            }
            other => other.map_err(|e| e.text()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chatgpt::{
        SCOPES,
        testing::{self, Fixture, Visit, settled},
    };
    use std::sync::atomic::Ordering;

    const TOKEN: &str = "/api/accounts/oauth/token";

    fn file(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join("chatgpt.json")).unwrap_or_default()
    }

    /// Everything written under the service's folder, to look for leaks in.
    fn everything_on_disk(dir: &std::path::Path) -> String {
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| std::fs::read_to_string(e.path()).unwrap_or_default()).collect()
    }

    fn only(service: &Service) -> Account {
        let mut accounts = service.snapshot().accounts;
        assert_eq!(accounts.len(), 1, "{accounts:?}");
        accounts.remove(0)
    }

    /// Make the account's access token look `left` seconds from expiring.
    fn age(service: &Service, id: &str, left: i64) {
        let tokens = service.vault.read(id).unwrap().unwrap();
        service.vault.write(id, &Tokens { expires_at: now_secs() + left, ..tokens }).unwrap();
    }

    fn renewed(tag: &str) -> testing::Reply {
        testing::json(200, serde_json::json!({"access_token": format!("access-{tag}"), "refresh_token": format!("refresh-{tag}"), "expires_in": 3600}))
    }

    fn grants(fixture: &Fixture, kind: &str) -> usize {
        fixture.requests("POST", TOKEN).iter().filter(|r| r.form().iter().any(|(k, v)| k == "grant_type" && v == kind)).count()
    }

    #[tokio::test]
    async fn a_first_sign_in_registers_exchanges_with_the_issued_client_and_connects() {
        let fixture = Fixture::start().await;
        let (service, store, dir) = fixture.service("first");
        fixture.on(
            "GET",
            "/v1/models",
            testing::json(
                200,
                serde_json::json!({"models": [
                    {"slug": "model-a", "display_name": "Model A", "visibility": "list"}, {"slug": "model-b", "display_name": "Model B", "visibility": "list"},
                ]}),
            ),
        );
        assert!(service.snapshot().accounts.is_empty() && service.snapshot().available);

        let visit = Visit::start(&service, SignInKind::New).await;
        // The host id was made and saved before the browser was sent anywhere.
        let host = visit.param("ext_agent_host_id").unwrap();
        assert!(host.starts_with("urn:uuid:") && file(&dir).contains(&host));
        assert_eq!((visit.client_id.as_str(), visit.param("agent_name_hint").as_deref()), ("dynamic_agent_client", Some("Chat")));
        assert!(visit.redirect.starts_with("http://127.0.0.1:") && visit.redirect.ends_with("/auth/callback"));
        assert_eq!(service.snapshot().signing_in, Some(Stage::Authorizing));

        fixture.grant("oaiapp_1", "user-1", &visit.nonce, SCOPES, "1");
        assert_eq!(visit.callback("the-code", &[("client_id", "oaiapp_1")]).await, Some(200));
        settled(&service).await;

        // Exchanged with the id that was issued, the verifier behind the
        // challenge, and the very redirect the browser was given.
        let form: HashMap<String, String> = fixture.last("POST", TOKEN).form().into_iter().collect();
        assert_eq!(form["client_id"], "oaiapp_1");
        assert_eq!(form["code"], "the-code");
        assert_eq!(form["redirect_uri"], visit.redirect);
        assert_eq!(auth::challenge(&form["code_verifier"]), visit.param("code_challenge").unwrap());

        let account = only(&service);
        assert_eq!((account.label.as_str(), account.status, account.active), ("user@example.com", AccountStatus::Connected, true));
        assert!(matches!(&account.catalog, Catalog::Ready(models) if models.len() == 2), "{:?}", account.catalog);
        assert!(service.snapshot().plan_notice, "the first plan sign-in is explained once");
        service.acknowledge_plan_notice();
        assert!(!service.snapshot().plan_notice);
        assert_eq!(service.access_token(&account.id).await.unwrap(), "access-1");
        // Tokens are in the credential store, under the profile's id, and nowhere on disk.
        assert_eq!(store.items.lock().unwrap().keys().collect::<Vec<_>>(), [&account.id]);
        let disk = everything_on_disk(&dir);
        assert!(disk.contains("oaiapp_1") && !disk.contains("access-1") && !disk.contains("refresh-1") && !disk.contains("eyJ"), "{disk}");
        // The callback can't be played again: nothing is listening.
        assert_eq!(visit.callback("the-code", &[("client_id", "oaiapp_1")]).await, None);

        // After a restart the account is still there and the host id is the same one.
        let again = fixture.service_in(&dir, store.clone());
        assert_eq!(only(&again).status, AccountStatus::Connected);
        assert_eq!(again.access_token(&account.id).await.unwrap(), "access-1");
        let visit = Visit::start(&again, SignInKind::New).await;
        assert_eq!(visit.param("ext_agent_host_id").unwrap(), host);
        again.cancel_sign_in();
    }

    #[tokio::test]
    async fn a_sign_in_that_goes_wrong_connects_nothing() {
        let fixture = Fixture::start().await;
        let (service, store, dir) = fixture.service("wrong");
        let nothing = |what: &str| {
            let snapshot = service.snapshot();
            assert!(snapshot.accounts.is_empty() && snapshot.signing_in.is_none(), "{what}: {snapshot:?}");
            assert!(store.items.lock().unwrap().is_empty(), "{what} left tokens behind");
            assert!(service.active_profile().is_none());
        };

        // Refused in the browser.
        let visit = Visit::start(&service, SignInKind::New).await;
        visit.get(&[("error", "access_denied"), ("state", &visit.state)]).await;
        settled(&service).await;
        nothing("a refusal");
        assert_eq!(fixture.count("POST", TOKEN), 0, "nothing is exchanged after a refusal");
        assert!(!service.snapshot().notice.unwrap().error);

        // A callback with the wrong state, or none, is turned away and exchanges nothing.
        let visit = Visit::start(&service, SignInKind::New).await;
        assert_eq!(visit.get(&[("code", "stolen"), ("state", "not-the-state"), ("client_id", "oaiapp_evil")]).await, Some(400));
        assert_eq!(visit.get(&[("code", "stolen"), ("client_id", "oaiapp_evil")]).await, Some(400));
        assert_eq!(visit.get(&[("error", "access_denied"), ("state", "not-the-state")]).await, Some(400));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!((fixture.count("POST", TOKEN), service.snapshot().signing_in), (0, Some(Stage::Authorizing)));
        // Called off: the listener closes, and a callback that comes late finds nobody.
        service.cancel_sign_in();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(visit.callback("late", &[("client_id", "oaiapp_1")]).await, None);
        nothing("a cancelled sign-in");
        assert_eq!(service.snapshot().notice, None);

        // No code; no client id from a registration.
        let visit = Visit::start(&service, SignInKind::New).await;
        visit.get(&[("state", &visit.state), ("client_id", "oaiapp_1")]).await;
        settled(&service).await;
        nothing("a callback without a code");
        let visit = Visit::start(&service, SignInKind::New).await;
        visit.callback("a-code", &[]).await;
        settled(&service).await;
        nothing("a registration without a client id");
        assert_eq!(fixture.count("POST", TOKEN), 0);

        // Nobody comes back in time.
        service.patience.store(80, Ordering::Relaxed);
        let visit = Visit::start(&service, SignInKind::New).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        nothing("a sign-in that timed out");
        assert_eq!(visit.callback("late", &[("client_id", "oaiapp_1")]).await, None);
        assert!(service.snapshot().notice.unwrap().text.contains("in time"));
        service.patience.store(60_000, Ordering::Relaxed);

        // The token endpoint's answer is wrong in one way after another.
        let answers: Vec<(&str, Box<dyn Fn(&Visit) -> testing::Reply>)> = vec![
            ("no ID token", Box::new(|_| testing::json(200, serde_json::json!({"access_token": "access-x", "refresh_token": "refresh-x", "scope": SCOPES})))),
            (
                "an ID token for another attempt",
                Box::new(|_| {
                    testing::json(
                        200,
                        serde_json::json!({
                            "access_token": "access-x", "refresh_token": "refresh-x", "scope": SCOPES, "id_token": testing::sign(&testing::claims("oaiapp_1", "user-1", "someone-else's-nonce")),
                        }),
                    )
                }),
            ),
            (
                "an ID token for another client",
                Box::new(|v| {
                    testing::json(
                        200,
                        serde_json::json!({
                            "access_token": "access-x", "refresh_token": "refresh-x", "scope": SCOPES, "id_token": testing::sign(&testing::claims("oaiapp_2", "user-1", &v.nonce)),
                        }),
                    )
                }),
            ),
            (
                "a forged ID token",
                Box::new(|v| {
                    testing::json(
                        200,
                        serde_json::json!({
                            "access_token": "access-x", "refresh_token": "refresh-x", "scope": SCOPES,
                            "id_token": testing::sign_with(&testing::claims("oaiapp_1", "user-1", &v.nonce), testing::OTHER_KEY_DER, testing::KID),
                        }),
                    )
                }),
            ),
            (
                "plan use with nothing to renew it",
                Box::new(|v| {
                    testing::json(
                        200,
                        serde_json::json!({
                            "access_token": "access-x", "scope": SCOPES, "id_token": testing::sign(&testing::claims("oaiapp_1", "user-1", &v.nonce)),
                        }),
                    )
                }),
            ),
            (
                "no access token",
                Box::new(|v| {
                    testing::json(
                        200,
                        serde_json::json!({
                            "refresh_token": "refresh-x", "scope": SCOPES, "id_token": testing::sign(&testing::claims("oaiapp_1", "user-1", &v.nonce)),
                        }),
                    )
                }),
            ),
            ("a spent code", Box::new(|_| testing::json(400, serde_json::json!({"error": "invalid_grant"})))),
        ];
        for (what, answer) in answers {
            // The client issued in an attempt whose exchange failed is tried again, not registered twice.
            let visit = Visit::start(&service, SignInKind::New).await;
            fixture.on("POST", TOKEN, answer(&visit));
            visit.callback("a-code", &[("client_id", "oaiapp_1")]).await;
            settled(&service).await;
            nothing(what);
            assert!(service.snapshot().notice.is_some_and(|n| n.error), "{what} should be reported");
        }
        let visit = Visit::start(&service, SignInKind::New).await;
        assert_eq!((visit.client_id.as_str(), visit.param("agent_name_hint")), ("oaiapp_1", None), "the issued client is kept after a failed exchange");
        service.cancel_sign_in();
        assert!(!everything_on_disk(&dir).contains("access-x"));
    }

    #[tokio::test]
    async fn reconnecting_keeps_the_client_and_takes_no_other_account() {
        let fixture = Fixture::start().await;
        let (service, store, _dir) = fixture.signed_in("reconnect").await;
        let id = only(&service).id;
        let kept = || store.items.lock().unwrap().get(&id).cloned();
        let before = kept();
        let exchanges = grants(&fixture, "authorization_code");

        // The saved client, the account named by its email and last ID token,
        // no new registration and no forced consent.
        let visit = Visit::start(&service, SignInKind::Reconnect(id.clone())).await;
        assert_eq!((visit.client_id.as_str(), visit.param("agent_name_hint"), visit.param("prompt")), ("oaiapp_1", None, None));
        assert_eq!(visit.param("login_hint").as_deref(), Some("user@example.com"));
        assert!(visit.param("id_token_hint").is_some_and(|hint| hint.starts_with("eyJ")));
        // A different client coming back is refused before anything is exchanged.
        visit.callback("a-code", &[("client_id", "oaiapp_other")]).await;
        settled(&service).await;
        assert_eq!((grants(&fixture, "authorization_code"), kept()), (exchanges, before.clone()));
        assert_eq!(only(&service).status, AccountStatus::Connected, "the working connection is left alone");

        // Signing in as someone else doesn't replace the account.
        let visit = Visit::start(&service, SignInKind::Reconnect(id.clone())).await;
        fixture.grant("oaiapp_1", "user-2", &visit.nonce, SCOPES, "intruder");
        visit.callback("a-code", &[]).await;
        settled(&service).await;
        assert_eq!(kept(), before);
        assert!(service.snapshot().notice.unwrap().text.contains("different ChatGPT account"));
        assert_eq!(service.access_token(&id).await.unwrap(), "access-user-1");

        // The same account, with the client id left out of the callback as it may be.
        let visit = Visit::start(&service, SignInKind::Reconnect(id.clone())).await;
        fixture.grant("oaiapp_1", "user-1", &visit.nonce, SCOPES, "again");
        visit.callback("a-code", &[]).await;
        settled(&service).await;
        assert_eq!(fixture.last("POST", TOKEN).form().iter().find(|(k, _)| k == "client_id").unwrap().1, "oaiapp_1");
        assert_eq!((only(&service).id.as_str(), service.access_token(&id).await.unwrap().as_str()), (id.as_str(), "access-again"));

        // Asking to turn plan use on is the one time consent is asked for again.
        let visit = Visit::start(&service, SignInKind::EnablePlan(id.clone())).await;
        assert_eq!((visit.param("prompt").as_deref(), visit.param("force_reconsent")), (Some("consent"), None));
        // One sign-in at a time.
        assert!(service.begin_sign_in(SignInKind::New).await.unwrap().is_err());
        service.cancel_sign_in();
    }

    #[tokio::test]
    async fn signing_in_without_plan_use_is_signed_in_and_no_more() {
        let fixture = Fixture::start().await;
        let (service, _store, _dir) = fixture.service("identity");
        fixture.on("GET", "/v1/models", testing::json(200, serde_json::json!({"models": [{"slug": "m", "display_name": "M", "visibility": "list"}]})));
        fixture.sign_in(&service, SignInKind::New, "oaiapp_1", "user-1", "openid profile email offline_access").await;
        let account = only(&service);
        assert_eq!((account.status, account.catalog.clone()), (AccountStatus::PlanDisabled, Catalog::Idle));
        assert!(!service.snapshot().plan_notice);
        // Neither the catalog nor a token is to be had without the plan scope.
        assert_eq!(service.access_token(&account.id).await, Err(AuthError::PlanDisabled));
        assert!(service.models(&account.id, true).await.is_err());
        assert_eq!(fixture.count("GET", "/v1/models"), 0);
        // A scope that merely looks like it doesn't count.
        fixture
            .sign_in(&service, SignInKind::Reconnect(account.id.clone()), "oaiapp_1", "user-1", "openid chatgpt.tokens.use.directly xchatgpt.tokens.use.direct")
            .await;
        assert_eq!(only(&service).status, AccountStatus::PlanDisabled);
        // Turned on by signing in again and granting it.
        fixture.sign_in(&service, SignInKind::EnablePlan(account.id.clone()), "oaiapp_1", "user-1", SCOPES).await;
        let account = only(&service);
        assert_eq!(account.status, AccountStatus::Connected);
        assert!(matches!(account.catalog, Catalog::Ready(_)));
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_refresh_and_the_rotated_token_survives_a_restart() {
        let fixture = Fixture::start().await;
        let (service, store, dir) = fixture.signed_in("refresh").await;
        let id = only(&service).id;
        age(&service, &id, 30);
        fixture.on("POST", TOKEN, renewed("2").after(Duration::from_millis(150)));
        let callers: Vec<_> = (0..8)
            .map(|_| {
                let (service, id) = (service.clone(), id.clone());
                tokio::spawn(async move { service.access_token(&id).await })
            })
            .collect();
        for caller in callers {
            assert_eq!(caller.await.unwrap().unwrap(), "access-2");
        }
        assert_eq!(grants(&fixture, "refresh_token"), 1, "eight callers, one renewal");
        assert_eq!(fixture.last("POST", TOKEN).form().iter().find(|(k, _)| k == "refresh_token").unwrap().1, "refresh-user-1");
        // No scope came back, so what was granted stands.
        assert_eq!(only(&service).status, AccountStatus::Connected);

        // A restart reads the rotated tokens; nothing is renewed again.
        let again = fixture.service_in(&dir, store.clone());
        assert_eq!(again.access_token(&id).await.unwrap(), "access-2");
        assert_eq!(again.vault.read(&id).unwrap().unwrap().refresh, "refresh-2");
        assert_eq!(grants(&fixture, "refresh_token"), 1);
        // And when it next renews, it is with the rotated refresh token.
        age(&again, &id, 0);
        fixture.on("POST", TOKEN, renewed("3"));
        assert_eq!(again.access_token(&id).await.unwrap(), "access-3");
        assert_eq!(fixture.last("POST", TOKEN).form().iter().find(|(k, _)| k == "refresh_token").unwrap().1, "refresh-2");
        // A token OpenAI refused though it looked fresh is renewed once on request.
        fixture.on("POST", TOKEN, renewed("4"));
        assert_eq!(again.renew(&id, "access-3").await.unwrap(), "access-4");
        assert_eq!(again.renew(&id, "access-3").await.unwrap(), "access-4", "a token already replaced isn't renewed again");
        assert_eq!(grants(&fixture, "refresh_token"), 3);
    }

    #[tokio::test]
    async fn a_renewal_is_seen_through_when_whoever_asked_stops_waiting() {
        let fixture = Fixture::start().await;
        let (service, store, dir) = fixture.signed_in("abandoned").await;
        let id = only(&service).id;
        age(&service, &id, -5);
        fixture.on("POST", TOKEN, renewed("2").after(Duration::from_millis(200)));
        // As a turn cancelled while its token was being renewed: the wait is dropped mid-request.
        let waited = tokio::time::timeout(Duration::from_millis(60), service.access_token(&id)).await;
        assert!(waited.is_err(), "the renewal was still under way");
        tokio::time::sleep(Duration::from_millis(400)).await;
        // OpenAI has spent the old refresh token; the new one was saved all the same.
        assert_eq!(fixture.service_in(&dir, store.clone()).vault.read(&id).unwrap().unwrap().refresh, "refresh-2");
        assert_eq!(service.access_token(&id).await.unwrap(), "access-2");
        assert_eq!(grants(&fixture, "refresh_token"), 1);
        // A model list abandoned halfway doesn't read as loading for ever, either.
        fixture.on(
            "GET",
            "/v1/models",
            testing::json(200, serde_json::json!({"models": [{"slug": "m", "display_name": "M", "visibility": "list"}]})).after(Duration::from_millis(200)),
        );
        assert!(tokio::time::timeout(Duration::from_millis(60), service.models(&id, true)).await.is_err());
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(matches!(only(&service).catalog, Catalog::Ready(models) if models.len() == 1));
    }

    #[tokio::test]
    async fn a_dead_refresh_token_asks_for_reconnect_and_passing_trouble_does_not() {
        let fixture = Fixture::start().await;
        let (service, store, _dir) = fixture.signed_in("dead").await;
        let id = only(&service).id;

        // OpenAI is having trouble: still signed in, tokens untouched. One
        // with life left in it is used as it is.
        fixture.on("POST", TOKEN, testing::json(503, serde_json::json!({"error": "invalid_grant"})));
        age(&service, &id, 30);
        assert_eq!(service.access_token(&id).await.unwrap(), "access-user-1");
        age(&service, &id, -5);
        assert!(matches!(service.access_token(&id).await, Err(AuthError::Trouble(_))));
        assert_eq!(only(&service).status, AccountStatus::Connected);
        assert!(store.items.lock().unwrap().contains_key(&id));

        // A misconfigured client is not an expired sign-in either.
        fixture.on("POST", TOKEN, testing::json(401, serde_json::json!({"error": "invalid_client"})));
        assert!(matches!(service.access_token(&id).await, Err(AuthError::Trouble(_))));
        assert_eq!(only(&service).status, AccountStatus::Connected);

        // The refresh token is spent: its tokens go, the registration stays.
        let before = grants(&fixture, "refresh_token");
        fixture.on("POST", TOKEN, testing::json(400, serde_json::json!({"error": "refresh_token_reused"})));
        assert_eq!(service.access_token(&id).await, Err(AuthError::NeedsReconnect));
        assert_eq!(only(&service).status, AccountStatus::NeedsReconnect);
        assert!(store.items.lock().unwrap().is_empty());
        // It isn't asked again and again.
        assert_eq!(service.access_token(&id).await, Err(AuthError::NeedsReconnect));
        assert!(service.models(&id, true).await.is_err());
        assert_eq!(grants(&fixture, "refresh_token"), before + 1);
        // Reconnecting uses the registration that was kept.
        let visit = Visit::start(&service, SignInKind::Reconnect(id.clone())).await;
        assert_eq!((visit.client_id.as_str(), visit.param("id_token_hint")), ("oaiapp_1", None));
        fixture.grant("oaiapp_1", "user-1", &visit.nonce, SCOPES, "back");
        visit.callback("a-code", &[]).await;
        settled(&service).await;
        assert_eq!((only(&service).status, service.access_token(&id).await.unwrap().as_str()), (AccountStatus::Connected, "access-back"));
    }

    #[tokio::test]
    async fn signing_out_revokes_clears_and_stays_signed_out_through_a_refresh() {
        let fixture = Fixture::start().await;
        let (service, store, dir) = fixture.signed_in("signout").await;
        let id = only(&service).id;
        let host = service.state.lock().unwrap().registry.host_id.clone();
        fixture.on("POST", "/api/accounts/oauth/revoke", testing::text(200, ""));

        // A renewal is under way when the person signs out.
        age(&service, &id, -5);
        fixture.on("POST", TOKEN, renewed("2").after(Duration::from_millis(250)));
        let renewing = {
            let (service, id) = (service.clone(), id.clone());
            tokio::spawn(async move { service.access_token(&id).await })
        };
        tokio::time::sleep(Duration::from_millis(60)).await;
        service.sign_out(&id, false);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(only(&service).status, AccountStatus::SignedOut, "signed out at once, before the renewal answers");
        assert_eq!(renewing.await.unwrap(), Err(AuthError::SignedOut), "the renewal doesn't bring the session back");
        for _ in 0..200 {
            if service.snapshot().notice.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The token revoked is the one the renewal had just been given.
        let revoked = fixture.last("POST", "/api/accounts/oauth/revoke").form();
        assert_eq!(
            revoked,
            [("token", "refresh-2"), ("token_type_hint", "refresh_token"), ("client_id", "oaiapp_1")].map(|(k, v)| (k.to_string(), v.to_string()))
        );
        assert!(store.items.lock().unwrap().is_empty() && service.vault.cached(&id).is_none());
        assert!(!service.snapshot().notice.unwrap().error);
        // Nothing more is asked of OpenAI for it.
        let (tokens, models) = (fixture.count("POST", TOKEN), fixture.count("GET", "/v1/models"));
        assert_eq!(service.access_token(&id).await, Err(AuthError::SignedOut));
        assert!(service.models(&id, true).await.is_err());
        assert_eq!((fixture.count("POST", TOKEN), fixture.count("GET", "/v1/models")), (tokens, models));
        assert_eq!(only(&service).catalog, Catalog::Idle);
        // The registration and the host id are kept, to sign in to again.
        let visit = Visit::start(&service, SignInKind::Reconnect(id.clone())).await;
        assert_eq!((visit.client_id.as_str(), visit.param("ext_agent_host_id").unwrap(), visit.param("id_token_hint")), ("oaiapp_1", host.clone(), None));
        fixture.grant("oaiapp_1", "user-1", &visit.nonce, SCOPES, "back");
        visit.callback("a-code", &[]).await;
        settled(&service).await;
        assert_eq!(only(&service).status, AccountStatus::Connected);

        // OpenAI can't be told: signed out here all the same, and the person hears of it.
        fixture.on("POST", "/api/accounts/oauth/revoke", testing::text(500, ""));
        service.sign_out(&id, false);
        for _ in 0..200 {
            if service.snapshot().notice.is_some_and(|n| n.error) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(service.snapshot().notice.unwrap().text.contains("didn't confirm"));
        assert!(store.items.lock().unwrap().is_empty());
        assert_eq!(only(&service).status, AccountStatus::SignedOut);
        // Forgetting takes the registration too, and still not the host id.
        service.sign_out(&id, true);
        for _ in 0..200 {
            if service.snapshot().accounts.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(service.snapshot().accounts.is_empty());
        assert!(file(&dir).contains(&host) && !file(&dir).contains("oaiapp_1"));
    }

    #[tokio::test]
    async fn a_locked_keychain_is_said_and_never_worked_around() {
        let fixture = Fixture::start().await;
        let (service, store, dir) = fixture.service("locked");
        // Locked when the sign-in is to be saved: it fails, and nothing is kept anywhere.
        let visit = Visit::start(&service, SignInKind::New).await;
        fixture.grant("oaiapp_1", "user-1", &visit.nonce, SCOPES, "1");
        store.locked.store(true, Ordering::SeqCst);
        visit.callback("a-code", &[("client_id", "oaiapp_1")]).await;
        settled(&service).await;
        assert!(service.snapshot().accounts.is_empty());
        assert!(service.snapshot().notice.unwrap().text.contains("Keychain"));
        assert!(!everything_on_disk(&dir).contains("access-1") && !everything_on_disk(&dir).contains("refresh-1"));

        // Locked later, with an account signed in: it is still signed in, and says why it can't be used.
        store.locked.store(false, Ordering::SeqCst);
        fixture.sign_in(&service, SignInKind::New, "oaiapp_1", "user-1", SCOPES).await;
        let id = only(&service).id;
        let restarted = fixture.service_in(&dir, store.clone());
        store.locked.store(true, Ordering::SeqCst);
        assert!(matches!(restarted.access_token(&id).await, Err(AuthError::Keychain(_))));
        assert_eq!(only(&restarted).status, AccountStatus::Connected, "locked is not signed out");
        store.locked.store(false, Ordering::SeqCst);
        assert_eq!(restarted.access_token(&id).await.unwrap(), "access-user-1");
        assert!(!everything_on_disk(&dir).contains("access-user-1"));
        // An item that isn't there at all is a different thing: that one needs signing in to again.
        store.items.lock().unwrap().clear();
        let fresh = fixture.service_in(&dir, store.clone());
        assert_eq!(fresh.access_token(&id).await, Err(AuthError::NeedsReconnect));
        assert_eq!(only(&fresh).status, AccountStatus::NeedsReconnect);
    }

    #[tokio::test]
    async fn each_account_has_its_own_models_and_a_list_that_fails_or_is_empty_says_so() {
        let fixture = Fixture::start().await;
        let (service, _store, _dir) = fixture.signed_in("catalog").await;
        let first = only(&service).id;
        // A second account, with a list of its own.
        fixture.on(
            "GET",
            "/v1/models",
            testing::json(200, serde_json::json!({"models": [{"slug": "model-z", "display_name": "Model Z", "visibility": "list"}]})),
        );
        fixture.sign_in(&service, SignInKind::New, "oaiapp_2", "user-2", SCOPES).await;
        let snapshot = service.snapshot();
        let second = snapshot.active().unwrap().id.clone();
        assert_ne!(first, second);
        assert_eq!(snapshot.accounts.len(), 2);
        assert_eq!(fixture.last("GET", "/v1/models").header("authorization"), Some("Bearer access-user-2"));
        let slugs = |id: &str| service.cached_models(id).unwrap().iter().map(|m| m.slug.clone()).collect::<Vec<_>>();
        assert_eq!((slugs(&first), slugs(&second)), (vec!["model-a".to_string(), "model-b".to_string()], vec!["model-z".to_string()]));
        // Switching back changes whose requests are made, and nothing else.
        service.use_account(&first);
        settled(&service).await;
        assert_eq!(service.active_profile().unwrap().id, first);
        assert_eq!(slugs(&first), ["model-a", "model-b"]);

        let catalog = |id: &str| service.snapshot().accounts.into_iter().find(|a| a.id == id).unwrap().catalog;
        fixture.on("GET", "/v1/models", testing::json(200, serde_json::json!({"models": []})));
        assert!(service.models(&first, true).await.unwrap().is_empty());
        assert_eq!(catalog(&first), Catalog::Empty);
        fixture.on(
            "GET",
            "/v1/models",
            testing::json(403, serde_json::json!({"error": {"code": "subscription_sharing_user_not_eligible", "message": "Not available."}})),
        );
        let why = service.models(&first, true).await.unwrap_err();
        assert!(why.contains("isn't available") && matches!(catalog(&first), Catalog::Failed(_)), "{why}");
        assert_eq!(slugs(&second), ["model-z"], "the other account's list is untouched");
        // Asking again once it works puts it right.
        fixture.script(
            "GET",
            "/v1/models",
            vec![
                testing::json(401, serde_json::json!({"detail": "token not accepted"})),
                testing::json(200, serde_json::json!({"models": [{"slug": "model-a", "display_name": "Model A", "visibility": "list"}]})),
            ],
        );
        fixture.on("POST", TOKEN, renewed("fresh"));
        assert_eq!(service.models(&first, true).await.unwrap().len(), 1);
        assert_eq!(fixture.last("GET", "/v1/models").header("authorization"), Some("Bearer access-fresh"), "refused once, renewed once");
        assert!(matches!(catalog(&first), Catalog::Ready(_)));
    }
}
