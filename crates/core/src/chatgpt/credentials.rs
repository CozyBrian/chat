//! What a ChatGPT sign-in leaves behind, and where.
//!
//! - Tokens go in the Keychain: one item for each registration, under a
//!   service of their own. Nowhere else: not settings, not the thread
//!   database, not a file. Where there is no credential store the feature is
//!   off rather than falling back to plaintext.
//! - What isn't secret goes in `chatgpt.json` beside the settings: this
//!   installation's host id, the accounts signed in to and which is in use.
//!   It stays on this machine.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// A token this close to expiring, in seconds, is renewed before it's used.
pub const REFRESH_SKEW: i64 = 60;

/// One registration's tokens, with enough of what was verified at sign-in to
/// tell whose they are. Opaque: nothing reads into a token, and they are
/// never printed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub access: String,
    /// Empty for a sign-in that granted nothing renewable.
    pub refresh: String,
    /// Kept only to name the account at the next sign-in (`id_token_hint`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// When the access token stops working, in Unix seconds.
    pub expires_at: i64,
    pub scopes: Vec<String>,
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens").field("client_id", &self.client_id).field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

impl Tokens {
    /// Usable for a while yet at `now`.
    pub fn fresh(&self, now: i64) -> bool {
        !self.access.is_empty() && self.expires_at - now > REFRESH_SKEW
    }
    /// The same registration as `profile`: an item under its name that says
    /// otherwise isn't its tokens.
    pub fn belongs_to(&self, profile: &Profile) -> bool {
        self.issuer == profile.issuer && self.subject == profile.subject && self.client_id == profile.client_id
    }
    pub fn has_plan(&self) -> bool {
        self.scopes.iter().any(|s| s == super::PLAN_SCOPE)
    }
}

/// Why the credential store didn't answer. An item that isn't there is not
/// an error: reads say `None`.
#[derive(Clone, Debug, PartialEq)]
pub enum SecretError {
    /// It is there but wouldn't open: locked, or the person said no.
    Locked(String),
    /// This system has no credential store Chat can use.
    Unavailable,
    Other(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretError::Locked(why) => write!(f, "the Keychain is locked or access was denied ({why})"),
            SecretError::Unavailable => write!(f, "there is no secure credential store on this system"),
            SecretError::Other(why) => write!(f, "the Keychain failed ({why})"),
        }
    }
}

/// The operating system's credential store.
pub trait SecretStore: Send + Sync {
    fn available(&self) -> bool {
        true
    }
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, SecretError>;
    fn set(&self, account: &str, secret: &[u8]) -> Result<(), SecretError>;
    /// Deleting what isn't there succeeds.
    fn delete(&self, account: &str) -> Result<(), SecretError>;
}

/// Apart from the remote-access key's service, so neither can read the other's.
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "Chat ChatGPT";

#[cfg(target_os = "macos")]
pub struct Keychain;

#[cfg(target_os = "macos")]
impl Keychain {
    fn error(error: security_framework::base::Error) -> SecretError {
        // errSecAuthFailed, errSecInteractionNotAllowed, errSecUserCanceled, errSecInteractionRequired
        const REFUSED: [i32; 4] = [-25293, -25308, -128, -25315];
        let why = error.message().unwrap_or_else(|| format!("error {}", error.code()));
        if REFUSED.contains(&error.code()) { SecretError::Locked(why) } else { SecretError::Other(why) }
    }
    fn missing(error: &security_framework::base::Error) -> bool {
        // errSecItemNotFound
        error.code() == -25300
    }
}

#[cfg(target_os = "macos")]
impl SecretStore for Keychain {
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, SecretError> {
        match security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, account) {
            Ok(secret) => Ok(Some(secret)),
            Err(e) if Self::missing(&e) => Ok(None),
            Err(e) => Err(Self::error(e)),
        }
    }
    fn set(&self, account: &str, secret: &[u8]) -> Result<(), SecretError> {
        security_framework::passwords::set_generic_password(KEYCHAIN_SERVICE, account, secret).map_err(Self::error)
    }
    fn delete(&self, account: &str) -> Result<(), SecretError> {
        match security_framework::passwords::delete_generic_password(KEYCHAIN_SERVICE, account) {
            Err(e) if !Self::missing(&e) => Err(Self::error(e)),
            _ => Ok(()),
        }
    }
}

/// Where there's no credential store: nothing is kept, and the feature says so.
pub struct NoStore;

impl SecretStore for NoStore {
    fn available(&self) -> bool {
        false
    }
    fn get(&self, _: &str) -> Result<Option<Vec<u8>>, SecretError> {
        Err(SecretError::Unavailable)
    }
    fn set(&self, _: &str, _: &[u8]) -> Result<(), SecretError> {
        Err(SecretError::Unavailable)
    }
    fn delete(&self, _: &str) -> Result<(), SecretError> {
        Ok(())
    }
}

pub fn system_store() -> Arc<dyn SecretStore> {
    #[cfg(target_os = "macos")]
    return Arc::new(Keychain);
    #[cfg(not(target_os = "macos"))]
    return Arc::new(NoStore);
}

/// Whether an account's tokens are there to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    #[default]
    Connected,
    /// Its tokens stopped working; the registration is kept to sign in to again.
    NeedsReconnect,
    /// The person signed out; likewise kept.
    SignedOut,
}

/// One registration: a ChatGPT account and workspace this app was authorized
/// for. Two can share an email and are still two.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Chat's own name for it, random: what its Keychain item and its threads
    /// are filed under.
    pub id: String,
    /// The client id OpenAI issued for it, used for every later exchange.
    pub client_id: String,
    pub issuer: String,
    /// Who it is, from the verified ID token. The email is only for showing.
    pub subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What was granted, as last told.
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub link: Link,
    /// The model last picked under this account, by slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Profile {
    pub fn has_plan(&self) -> bool {
        self.scopes.iter().any(|s| s == super::PLAN_SCOPE)
    }
    /// Signed in with plan use granted: requests can be made.
    pub fn usable(&self) -> bool {
        self.link == Link::Connected && self.has_plan()
    }
    /// What to call it in the interface.
    pub fn label(&self) -> String {
        self.email.clone().or_else(|| self.name.clone()).unwrap_or_else(|| "ChatGPT account".into())
    }
}

/// The accounts and this installation's identity. No secrets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Registry {
    /// This installation, to OpenAI: random, made once before the first
    /// sign-in and kept through sign-outs. Says nothing of the person or the
    /// machine, and isn't copied to another.
    pub host_id: String,
    /// The account requests are made under.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    pub profiles: Vec<Profile>,
    /// A client id issued in a sign-in whose code exchange then failed, to
    /// try again with rather than register once more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_client: Option<String>,
    /// The person has been told, once, that requests use their plan.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub plan_notice_seen: bool,
    /// The person has been told what Explore and Code send to their account.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tools_notice_seen: bool,
}

impl Registry {
    pub fn path() -> Option<PathBuf> {
        crate::settings::dir().map(|d| d.join("chatgpt.json"))
    }
    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    /// Written whole or not at all, for the owner's eyes only.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }
    pub fn profile_mut(&mut self, id: &str) -> Option<&mut Profile> {
        self.profiles.iter_mut().find(|p| p.id == id)
    }
    pub fn active_profile(&self) -> Option<&Profile> {
        self.active.as_deref().and_then(|id| self.profile(id))
    }
}

/// The tokens, by profile id: the credential store, a copy in memory so a
/// request doesn't wait on it, and the lock a renewal takes.
pub struct Vault {
    secrets: Arc<dyn SecretStore>,
    /// Where lock files go, so other processes with the same accounts wait too.
    lock_dir: Option<PathBuf>,
    cache: Mutex<HashMap<String, Tokens>>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// Held while one account's tokens are renewed. Refresh tokens rotate: two
/// renewals at once would leave one of them holding a spent token.
pub struct RefreshLock {
    _here: tokio::sync::OwnedMutexGuard<()>,
    /// Closing the file lets the next process in.
    _everywhere: Option<std::fs::File>,
}

impl Vault {
    pub fn new(secrets: Arc<dyn SecretStore>, lock_dir: Option<PathBuf>) -> Self {
        Self { secrets, lock_dir, cache: Mutex::default(), locks: Mutex::default() }
    }
    pub fn available(&self) -> bool {
        self.secrets.available()
    }
    /// The copy in memory, if it was read or written before.
    pub fn cached(&self, profile: &str) -> Option<Tokens> {
        self.cache.lock().unwrap().get(profile).cloned()
    }
    /// Read from the credential store itself, which may block and may ask
    /// the person. What can't be read as tokens counts as missing.
    pub fn read(&self, profile: &str) -> Result<Option<Tokens>, SecretError> {
        let tokens = self.secrets.get(profile)?.and_then(|bytes| serde_json::from_slice::<Tokens>(&bytes).ok());
        let mut cache = self.cache.lock().unwrap();
        match &tokens {
            Some(tokens) => cache.insert(profile.to_string(), tokens.clone()),
            None => cache.remove(profile),
        };
        Ok(tokens)
    }
    /// Replace the whole set at once: access token, expiry, scopes and the
    /// rotated refresh token change together or not at all.
    pub fn write(&self, profile: &str, tokens: &Tokens) -> Result<(), SecretError> {
        let bytes = serde_json::to_vec(tokens).map_err(|e| SecretError::Other(e.to_string()))?;
        self.secrets.set(profile, &bytes)?;
        self.cache.lock().unwrap().insert(profile.to_string(), tokens.clone());
        Ok(())
    }
    /// Keep tokens in memory only, when the credential store wouldn't take them.
    pub fn hold(&self, profile: &str, tokens: &Tokens) {
        self.cache.lock().unwrap().insert(profile.to_string(), tokens.clone());
    }
    /// Forget an account's tokens. The copy in memory goes whatever the
    /// credential store says.
    pub fn clear(&self, profile: &str) -> Result<(), SecretError> {
        self.cache.lock().unwrap().remove(profile);
        self.secrets.delete(profile)
    }
    /// Wait for the turn to renew `profile`'s tokens: behind anyone in this
    /// process, then behind any other process. Whoever gets it reads the
    /// tokens again, since the one before may have renewed them.
    pub async fn lock(&self, profile: &str) -> RefreshLock {
        let lock = self.locks.lock().unwrap().entry(profile.to_string()).or_default().clone();
        let here = lock.lock_owned().await;
        let path = self.lock_dir.as_ref().map(|dir| dir.join(format!("chatgpt-{profile}.lock")));
        let everywhere = match path {
            Some(path) => tokio::task::spawn_blocking(move || lock_file(&path)).await.ok().flatten(),
            None => None,
        };
        RefreshLock { _here: here, _everywhere: everywhere }
    }
}

/// An exclusive lock on a file made for it. Without one (a folder that can't
/// be written) the lock within this process still holds.
fn lock_file(path: &Path) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok()?;
    }
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path).ok()?;
    // SAFETY: the descriptor is open for as long as `file` is, which the caller keeps.
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0).then_some(file)
}

/// A credential store in memory, for tests: it can be locked, and counts its writes.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct MemoryStore {
    pub items: Mutex<HashMap<String, Vec<u8>>>,
    pub locked: std::sync::atomic::AtomicBool,
    pub writes: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "test-support"))]
impl MemoryStore {
    fn check(&self) -> Result<(), SecretError> {
        if self.locked.load(std::sync::atomic::Ordering::SeqCst) { Err(SecretError::Locked("locked".into())) } else { Ok(()) }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl SecretStore for MemoryStore {
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, SecretError> {
        self.check()?;
        Ok(self.items.lock().unwrap().get(account).cloned())
    }
    fn set(&self, account: &str, secret: &[u8]) -> Result<(), SecretError> {
        self.check()?;
        self.writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.items.lock().unwrap().insert(account.to_string(), secret.to_vec());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), SecretError> {
        self.check()?;
        self.items.lock().unwrap().remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens() -> Tokens {
        Tokens {
            access: "access-secret".into(),
            refresh: "refresh-secret".into(),
            id: Some("id-secret".into()),
            expires_at: 1_000,
            scopes: vec!["openid".into(), crate::chatgpt::PLAN_SCOPE.into()],
            issuer: crate::chatgpt::ISSUER.into(),
            subject: "user-1".into(),
            client_id: "oaiapp_1".into(),
        }
    }

    #[test]
    fn tokens_never_print_their_secrets() {
        let shown = format!("{:?}", tokens());
        assert!(shown.contains("oaiapp_1"), "{shown}");
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn a_token_is_renewed_shortly_before_it_expires() {
        let t = tokens();
        assert!(t.fresh(1_000 - REFRESH_SKEW - 1));
        assert!(!t.fresh(1_000 - REFRESH_SKEW));
        assert!(!Tokens { access: String::new(), ..t }.fresh(0));
    }

    #[test]
    fn the_vault_keeps_tokens_in_the_store_and_drops_them_everywhere() {
        let store = Arc::new(MemoryStore::default());
        let vault = Vault::new(store.clone(), None);
        assert_eq!(vault.read("p").unwrap(), None);
        vault.write("p", &tokens()).unwrap();
        assert_eq!(vault.cached("p"), Some(tokens()));
        // Another vault, as after a restart, reads what the first one wrote.
        assert_eq!(Vault::new(store.clone(), None).read("p").unwrap(), Some(tokens()));
        vault.clear("p").unwrap();
        assert_eq!((vault.cached("p"), vault.read("p").unwrap()), (None, None));
        assert!(store.items.lock().unwrap().is_empty());
    }

    #[test]
    fn a_locked_store_is_an_error_not_a_missing_account_and_nothing_is_written_elsewhere() {
        let dir = std::env::temp_dir().join(format!("chat-chatgpt-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(MemoryStore::default());
        let vault = Vault::new(store.clone(), Some(dir.clone()));
        vault.write("p", &tokens()).unwrap();
        store.locked.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(vault.read("p"), Err(SecretError::Locked(_))));
        assert!(matches!(vault.write("p", &tokens()), Err(SecretError::Locked(_))));
        // No file took the tokens in the store's place.
        let leaked = std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0);
        assert_eq!(leaked, 0);
        assert!(matches!(NoStore.set("p", b"x"), Err(SecretError::Unavailable)));
        assert!(!NoStore.available());
    }

    #[test]
    fn the_registry_round_trips_without_secrets_and_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("chat-chatgpt-registry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("chatgpt.json");
        assert_eq!(Registry::load(&path), Registry::default());
        let profile = Profile {
            id: "p1".into(),
            client_id: "oaiapp_1".into(),
            issuer: crate::chatgpt::ISSUER.into(),
            subject: "user-1".into(),
            email: Some("a@example.com".into()),
            name: None,
            scopes: vec![crate::chatgpt::PLAN_SCOPE.into()],
            link: Link::Connected,
            model: Some("m".into()),
        };
        let registry = Registry { host_id: "urn:uuid:x".into(), active: Some("p1".into()), profiles: vec![profile.clone()], ..Default::default() };
        registry.save(&path).unwrap();
        assert_eq!(Registry::load(&path), registry);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(profile.usable() && tokens().belongs_to(&profile));
        assert!(!Profile { link: Link::SignedOut, ..profile.clone() }.usable());
        assert!(!Profile { scopes: vec!["openid".into()], ..profile.clone() }.usable());
        assert!(!tokens().belongs_to(&Profile { client_id: "oaiapp_2".into(), ..profile }));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
