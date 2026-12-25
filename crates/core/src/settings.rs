//! What survives a restart, stored as JSON in Application Support: the projects on
//! the rail and the agents that can be started. No credentials live here; each
//! agent uses whatever sign-in its own CLI already holds, and OpenAI's (a
//! ChatGPT sign-in) is in the Keychain (see `crate::chatgpt`).
pub use crate::agent::AgentSpec;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

mod color_theme;
pub use color_theme::{Appearance, AppearanceMode, ColorTheme};

/// What sending another message does while the agent is still working.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FollowUpMode {
    /// Hold the message until the current turn finishes.
    Queue,
    /// Deliver the message to the running turn immediately.
    #[default]
    Steer,
}

/// What orders the thread list, newest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSort {
    /// The latest message sent or turn finished.
    #[default]
    LastActive,
    /// The first message sent.
    Created,
}

/// How a turn's thinking and tool calls show in the transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityMode {
    /// Never shown; edits that open a diff still are.
    Hidden,
    /// Shown while the turn runs, then folded into one line at its end.
    #[default]
    Summary,
    /// Always shown in place.
    Visible,
}

/// When a file being edited is written back to disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveMode {
    /// When the editor loses focus: another pane, tab or window.
    #[default]
    FocusChange,
    /// A moment after typing stops.
    AfterDelay,
    /// Only with ⌘ S.
    Manual,
}
impl SaveMode {
    pub const ALL: [SaveMode; 3] = [Self::FocusChange, Self::AfterDelay, Self::Manual];
    pub fn name(self) -> &'static str {
        match self {
            Self::FocusChange => "On focus change",
            Self::AfterDelay => "After a delay",
            Self::Manual => crate::text!("Only with {}", keys("secondary-s")),
        }
    }
}

/// Whether a push that lands throws confetti, and where.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confetti {
    /// A burst from the push button.
    #[default]
    Button,
    /// A shower across the whole window.
    Window,
    Off,
}

/// The chime dictation plays when it starts listening and when it stops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceSoundTheme {
    #[default]
    Marimba,
    Pop,
    Off,
}

impl VoiceSoundTheme {
    pub const ALL: [Self; 3] = [Self::Marimba, Self::Pop, Self::Off];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Marimba => "Marimba",
            Self::Pop => "Pop",
            Self::Off => "Off",
        }
    }

    pub const fn start_wav(self) -> Option<&'static [u8]> {
        match self {
            Self::Marimba => Some(include_bytes!("../../../assets/sounds/marimba_start.wav")),
            Self::Pop => Some(include_bytes!("../../../assets/sounds/pop_start.wav")),
            Self::Off => None,
        }
    }

    pub const fn stop_wav(self) -> Option<&'static [u8]> {
        match self {
            Self::Marimba => Some(include_bytes!("../../../assets/sounds/marimba_stop.wav")),
            Self::Pop => Some(include_bytes!("../../../assets/sounds/pop_stop.wav")),
            Self::Off => None,
        }
    }
}

/// What turns dictated speech into text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceEngine {
    /// Handy's local engine when it's installed with a downloaded model,
    /// otherwise Apple's on-device SpeechAnalyzer.
    #[default]
    Auto,
    /// Handy's local `--transcribe-worker` (Parakeet / Qwen3 / Fluid GGUF).
    Handy,
    /// Apple's on-device SpeechAnalyzer (`chat-voice`).
    Apple,
}

impl VoiceEngine {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Handy, Self::Apple];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Handy → Apple)",
            Self::Handy => "Handy Local",
            Self::Apple => "Apple Speech",
        }
    }
}

/// A project on the rail: its main folder (where agents run and threads are
/// filed), the name it goes by, and any further folders it spans.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "SavedEntry")]
pub struct ProjectEntry {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<PathBuf>,
    /// What its threads and picks are filed under, for a project whose main
    /// folder is another's too. Without one, that's the main folder's path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// A picture it goes by on the rail in place of its initials: one of its
    /// own files, mostly, such as its favicon or app icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<PathBuf>,
}

/// Earlier settings listed projects as bare paths.
#[derive(Deserialize)]
#[serde(untagged)]
enum SavedEntry {
    Path(PathBuf),
    Full {
        path: PathBuf,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        folders: Vec<PathBuf>,
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        icon: Option<PathBuf>,
    },
}
impl From<SavedEntry> for ProjectEntry {
    fn from(saved: SavedEntry) -> Self {
        match saved {
            SavedEntry::Path(path) => Self { path, name: None, folders: Vec::new(), key: None, icon: None },
            SavedEntry::Full { path, name, folders, key, icon } => Self { path, name, folders, key, icon },
        }
    }
}

/// The providers Chat knows about. Display names may be edited, so preferences
/// identify them by backend/adapter rather than by the name of an agent.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    ClaudeCode,
    Codex,
    #[serde(rename = "openai")]
    OpenAi,
}

impl ProviderId {
    pub const ALL: [Self; 3] = [Self::ClaudeCode, Self::Codex, Self::OpenAi];

    pub fn of(agent: &AgentSpec) -> Option<Self> {
        if agent.is_chatgpt() {
            Some(Self::OpenAi)
        } else if agent.uses_claude_adapter() {
            Some(Self::ClaudeCode)
        } else if agent.uses_codex_adapter() {
            Some(Self::Codex)
        } else {
            None
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenAi => "OpenAI",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::OpenAi => "openai",
        }
    }
}

/// The models an agent offered, and the session setting they are picked with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownModels {
    pub setting: String,
    /// Model id, then the name to show.
    pub models: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub projects: Vec<ProjectEntry>,
    /// Any command that speaks ACP on stdio can be listed here.
    pub agents: Vec<AgentSpec>,
    /// Hidden for new picks, without removing agents, their picks or their threads.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    disabled_providers: BTreeSet<ProviderId>,
    /// Model IDs are scoped to the provider (or to a custom ACP agent by name).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    model_favorites: BTreeMap<String, BTreeSet<String>>,
    /// The models each agent offered when last connected, by agent name, so
    /// the model picker can list them before it connects again.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub known_models: BTreeMap<String, KnownModels>,
    /// OpenAI has been added to a list saved before Chat had it. Once is
    /// enough: taking it off the list afterwards sticks.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub offered_chatgpt: bool,
    /// Agents this load renamed, old name then new, for whatever else is
    /// kept by agent name (the thread database). Never saved.
    #[serde(skip)]
    pub agent_renames: Vec<(String, String)>,
    /// The agent new threads start with in projects that never picked one:
    /// the last one picked anywhere.
    pub agent: usize,
    #[serde(flatten)]
    pub appearance: Appearance,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_theme: Option<ColorTheme>,
    pub monospace_ui: bool,
    /// Whether text carets glide to where they're going rather than jump.
    pub smooth_caret: bool,
    /// Glass is opt-out on macOS; the two particle effects are opt-in.
    pub glass: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snow: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shooting_stars: Option<bool>,
    /// Interface and code fonts by family name; unset means the default.
    pub ui_font: Option<String>,
    pub mono_font: Option<String>,
    /// Base sizes for interface copy and monospace content; unset means the default.
    pub ui_font_size: Option<f32>,
    pub mono_font_size: Option<f32>,
    /// The code font's weight, 100 to 900; unset means regular (400).
    pub mono_font_weight: Option<u16>,
    /// The font and size of open files and diffs; unset follows the code font.
    pub editor_font: Option<String>,
    pub editor_font_size: Option<f32>,
    /// The font and size of terminals; unset follows the code font.
    pub terminal_font: Option<String>,
    pub terminal_font_size: Option<f32>,
    /// How messages sent during a running turn are delivered.
    pub follow_up_mode: FollowUpMode,
    /// How thinking and tool calls show in the transcript.
    pub activity: ActivityMode,
    /// What orders the thread list.
    pub thread_sort: ThreadSort,
    /// Whether threads that finish or need an answer out of sight post a
    /// system notification; unset means they do.
    pub notifications: Option<bool>,
    /// Whether the Mac is kept from idle sleep while a thread runs; unset means it is.
    pub keep_awake: Option<bool>,
    /// Whether, as well, the display is kept from dimming and sleeping then.
    pub keep_screen_on: bool,
    /// Columns per tab stop in code views; unset means the default (4).
    pub tab_width: Option<usize>,
    /// Whether code views draw indent guides; unset means they do.
    pub indent_guides: Option<bool>,
    /// Single clicks in the Files sidebar reuse a preview tab. Enabled by default.
    pub preview_tabs: Option<bool>,
    /// Whether editors wrap long lines to their width.
    pub word_wrap: bool,
    /// When edited files are saved.
    pub save_mode: SaveMode,
    /// How long typing pauses before an edit is saved, with `AfterDelay`.
    pub save_delay_ms: Option<u64>,
    /// The commit box's height, once dragged; unset means it grows with its text.
    pub commit_box_height: Option<f32>,
    /// Whether missions (tiny games from the status bar) are offered; unset means they are.
    pub missions: Option<bool>,
    /// Whether a push that lands throws confetti, and where.
    pub confetti: Confetti,
    /// What turns dictation into text (`auto`, `handy`, or `apple`).
    pub voice_engine: VoiceEngine,
    /// The chime dictation starts and stops with (`marimba`, `pop`, or `off`).
    pub voice_sound: VoiceSoundTheme,
    /// The Handy model file to run; `None` prefers a streaming Parakeet model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_handy_model: Option<String>,
    /// Whether an image's change shows before above after rather than beside it.
    pub image_diff_stacked: bool,
    /// Language servers beside or instead of the defaults, matched by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub language_servers: Vec<crate::lsp::ServerSpec>,
    /// The model and effort last picked in each project, by agent name, that
    /// new threads there start on. Chats are under the empty path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub project_picks: BTreeMap<PathBuf, BTreeMap<String, Picks>>,
    /// The agent last picked in each project, by name, that new threads there
    /// start with. Chats are under the empty path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub project_agents: BTreeMap<PathBuf, String>,
    /// What an agent that saves a pick as its own default (Codex does) started
    /// on before any pick, by agent name, so projects with no picks keep it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub base_picks: BTreeMap<String, Picks>,
    /// Where the app was last, to open there again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_open: Option<LastOpen>,
    /// The tabs open beside each project's chat, by what its threads are
    /// filed under, to open again on the next launch.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub project_tabs: BTreeMap<String, SavedTabs>,
    /// The Context panel's sections folded down to their headings, by key:
    /// a section stays folded in every thread until it's clicked open.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub folded_sections: BTreeSet<String>,
}

/// A project's tabs, in order. A launch opens on the chat, whichever was showing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTabs {
    pub tabs: Vec<SavedTab>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTab {
    pub kind: SavedTabKind,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

/// The tabs that can be opened again from nothing but their paths. The rest
/// (pages, commits' changes, logs, subagents) hold what a restart doesn't keep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedTabKind {
    Chat,
    File(PathBuf),
    /// A file's change from the Git panel, staged or not.
    GitDiff(PathBuf, bool),
    /// A shell in this folder: a new one, since the old one ended with the app.
    Terminal(PathBuf),
    /// A repository's commit graph, by its root.
    Commits(PathBuf),
}

/// The project and thread on show: the project by what its threads are filed
/// under (empty for chats), the thread by its id in the database. A thread
/// never written to has none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastOpen {
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<i64>,
}

/// Setting choices as (id, value).
pub type Picks = Vec<(String, String)>;

/// The commit box can't be dragged shorter than this.
pub const COMMIT_BOX_MIN: f32 = 96.;

/// Where settings live; `CHAT_CONFIG_DIR` overrides it, for trying things out.
pub fn dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CHAT_CONFIG_DIR") {
        return Some(dir.into());
    }
    if cfg!(windows) {
        // %APPDATA%, the roaming profile: where Windows apps keep settings.
        return Some(PathBuf::from(std::env::var_os("APPDATA")?).join("Chat"));
    }
    let home = crate::paths::home()?;
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Chat")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")).join("chat")
    })
}

impl Settings {
    pub fn load() -> Self {
        let mut settings = dir()
            .and_then(|d| std::fs::read(d.join("settings.json")).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        if settings.agents.is_empty() {
            settings.agents = AgentSpec::defaults();
        }
        settings.offer_chatgpt();
        settings.ensure_enabled_provider();
        if settings.rename_native() {
            // Written at once, so every window and the thread database agree on the names.
            let _ = settings.save();
        }
        settings.migrate_appearance();
        settings.agent = settings.agent.min(settings.agents.len() - 1);
        settings.ui_font_size = settings.ui_font_size.filter(|size| size.is_finite() && (11.0..=16.0).contains(size));
        settings.mono_font_size = settings.mono_font_size.filter(|size| size.is_finite() && (10.0..=16.0).contains(size));
        settings.editor_font_size = settings.editor_font_size.filter(|size| size.is_finite() && (10.0..=16.0).contains(size));
        settings.terminal_font_size = settings.terminal_font_size.filter(|size| size.is_finite() && (10.0..=18.0).contains(size));
        settings.mono_font_weight = settings.mono_font_weight.filter(|w| (100..=900).contains(w) && w % 100 == 0);
        settings.tab_width = settings.tab_width.filter(|width| (1..=8).contains(width));
        settings.commit_box_height = settings.commit_box_height.filter(|h| h.is_finite() && *h >= COMMIT_BOX_MIN);
        settings
    }

    pub fn provider_enabled(&self, provider: ProviderId) -> bool {
        !self.disabled_providers.contains(&provider)
    }

    pub fn agent_enabled(&self, agent: &AgentSpec) -> bool {
        ProviderId::of(agent).is_none_or(|provider| self.provider_enabled(provider))
    }

    /// Disabling a provider must leave a configured agent available for new chats.
    pub fn can_disable_provider(&self, provider: ProviderId) -> bool {
        if self.agents.is_empty() {
            return ProviderId::ALL.into_iter().any(|other| other != provider && self.provider_enabled(other));
        }
        self.agents.iter().any(|agent| ProviderId::of(agent) != Some(provider) && self.agent_enabled(agent))
    }

    /// Returns whether the setting changed. Refuses to disable the last provider.
    pub fn set_provider_enabled(&mut self, provider: ProviderId, enabled: bool) -> bool {
        if enabled {
            self.disabled_providers.remove(&provider)
        } else if self.can_disable_provider(provider) {
            self.disabled_providers.insert(provider)
        } else {
            false
        }
    }

    /// Recover if the settings file was edited by hand to disable every agent.
    fn ensure_enabled_provider(&mut self) {
        if !self.agents.iter().any(|agent| self.agent_enabled(agent))
            && let Some(provider) = self.agents.iter().find_map(ProviderId::of)
        {
            self.disabled_providers.remove(&provider);
        }
    }

    pub fn is_model_favorite(&self, provider: ProviderId, model: &str) -> bool {
        self.has_favorite(provider.key(), model)
    }

    /// Returns the model's new favorite state. Save settings to persist the change.
    pub fn toggle_model_favorite(&mut self, provider: ProviderId, model: &str) -> bool {
        self.toggle_favorite(provider.key(), model)
    }

    pub fn is_agent_model_favorite(&self, agent: &AgentSpec, model: &str) -> bool {
        match ProviderId::of(agent) {
            Some(provider) => self.is_model_favorite(provider, model),
            None => self.has_favorite(&format!("acp:{}", agent.name), model),
        }
    }

    pub fn toggle_agent_model_favorite(&mut self, agent: &AgentSpec, model: &str) -> bool {
        match ProviderId::of(agent) {
            Some(provider) => self.toggle_model_favorite(provider, model),
            None => self.toggle_favorite(&format!("acp:{}", agent.name), model),
        }
    }

    /// Note the models `agent` offers. Returns whether that is news, to save.
    pub fn note_models(&mut self, agent: &str, known: KnownModels) -> bool {
        if known.models.is_empty() || self.known_models.get(agent) == Some(&known) {
            return false;
        }
        self.known_models.insert(agent.to_string(), known);
        true
    }

    fn has_favorite(&self, key: &str, model: &str) -> bool {
        self.model_favorites.get(key).is_some_and(|models| models.contains(model))
    }

    fn toggle_favorite(&mut self, key: &str, model: &str) -> bool {
        if let Some(models) = self.model_favorites.get_mut(key)
            && models.remove(model)
        {
            if models.is_empty() {
                self.model_favorites.remove(key);
            }
            return false;
        }
        self.model_favorites.entry(key.to_string()).or_default().insert(model.to_string());
        true
    }

    /// A name for the native provider that no other agent on the list has.
    /// The same list always gives the same name.
    fn native_name(&self, skip: usize) -> String {
        let taken = |name: &str| self.agents.iter().enumerate().any(|(i, a)| i != skip && a.name.eq_ignore_ascii_case(name));
        let named = [crate::chatgpt::AGENT, "OpenAI (ChatGPT sign-in)", "OpenAI (native)"].into_iter().find(|name| !taken(name)).map(str::to_string);
        named.unwrap_or_else(|| (2..).map(|n| format!("{} {n}", crate::chatgpt::AGENT)).find(|name| !taken(name)).expect("a free name"))
    }
    /// Put OpenAI on an agent list saved before Chat had it, last, so the
    /// agents already there keep their places. Told by its backend, not its
    /// name; a name already taken gets a longer one.
    fn offer_chatgpt(&mut self) {
        if std::mem::replace(&mut self.offered_chatgpt, true) || self.agents.iter().any(AgentSpec::is_chatgpt) {
            return;
        }
        let name = self.native_name(usize::MAX);
        self.agents.push(AgentSpec::chatgpt(&name));
    }
    /// Call the native provider OpenAI where an earlier build listed it as
    /// ChatGPT. Which agent that is goes by its backend: an ACP command that
    /// happens to be called ChatGPT keeps its name, and so does a native
    /// agent the person named themselves. Nothing moves in the list, so
    /// whatever refers to an agent by its place still does. What is kept by
    /// the agent's name (each project's picks and last agent) follows the
    /// name; an entry already under the new name is someone else's and is
    /// left as it is. Returns whether anything changed.
    fn rename_native(&mut self) -> bool {
        let mut renames = Vec::new();
        for i in 0..self.agents.len() {
            let agent = &self.agents[i];
            if !agent.is_chatgpt() || !crate::chatgpt::FORMER_AGENT_NAMES.contains(&agent.name.as_str()) {
                continue;
            }
            let new = self.native_name(i);
            let old = std::mem::replace(&mut self.agents[i].name, new.clone());
            for picks in self.project_picks.values_mut() {
                if !picks.contains_key(&new)
                    && let Some(kept) = picks.remove(&old)
                {
                    picks.insert(new.clone(), kept);
                }
            }
            for last in self.project_agents.values_mut().filter(|last| **last == old) {
                *last = new.clone();
            }
            if !self.base_picks.contains_key(&new)
                && let Some(kept) = self.base_picks.remove(&old)
            {
                self.base_picks.insert(new.clone(), kept);
            }
            if !self.known_models.contains_key(&new)
                && let Some(kept) = self.known_models.remove(&old)
            {
                self.known_models.insert(new.clone(), kept);
            }
            renames.push((old, new));
        }
        let changed = !renames.is_empty();
        self.agent_renames.extend(renames);
        changed
    }
    fn migrate_appearance(&mut self) {
        let Some(old) = self.color_theme.take() else { return };
        if self.appearance == Appearance::default() {
            self.appearance = Appearance {
                light_theme_preset: ColorTheme::ChatLight,
                theme_preset: ColorTheme::ChatDark,
                ..Appearance::default()
            };
            // A concrete legacy palette always pinned its light or dark mode.
            self.appearance.select(old, !old.is_dark());
        }
    }
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
    /// Where Plan mode keeps the plan files it is asked to write for the
    /// project filed under `project`: Chat's own folder, never the project's.
    pub fn dir_for_plans(project: &str) -> Option<PathBuf> {
        use sha2::{Digest, Sha256};
        let name = Path::new(project).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
        let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).collect();
        let hash = hex::encode(&Sha256::digest(project.as_bytes())[..4]);
        Some(dir()?.join("plans").join(format!("{name}-{hash}")))
    }
    /// Where threads that belong to no project run.
    pub fn scratch() -> PathBuf {
        let dir = dir().unwrap_or_else(std::env::temp_dir).join("scratch");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_color_theme_keeps_its_mode_and_palette() {
        for (old, mode, light, dark) in [
            ("system", AppearanceMode::System, ColorTheme::ChatLight, ColorTheme::ChatDark),
            ("git_hub_dark", AppearanceMode::Dark, ColorTheme::ChatLight, ColorTheme::GitHubDark),
            ("paper", AppearanceMode::Light, ColorTheme::Paper, ColorTheme::ChatDark),
        ] {
            let mut settings: Settings = serde_json::from_value(serde_json::json!({ "color_theme": old })).unwrap();
            settings.migrate_appearance();
            assert_eq!(settings.appearance, Appearance {
                appearance_mode: mode, light_theme_preset: light, theme_preset: dark,
            });
            let serialized = serde_json::to_value(&settings).unwrap();
            assert!(serialized.get("color_theme").is_none());
            let restored: Settings = serde_json::from_value(serialized).unwrap();
            assert_eq!(restored.appearance, settings.appearance);
        }
    }

    #[test]
    fn saved_agents_stay_acp_and_gain_openai_once() {
        let saved = r#"{"agents": [{"name": "Claude Code", "command": "npx", "args": ["-y", "@agentclientprotocol/claude-agent-acp"]},
            {"name": "ChatGPT", "command": "my-acp-agent"}], "agent": 1}"#;
        let mut settings: Settings = serde_json::from_str(saved).unwrap();
        assert!(settings.agents.iter().all(|a| a.backend == crate::agent::Backend::Acp), "agents saved before backends are ACP");
        settings.offer_chatgpt();
        // Added last, as OpenAI, and told apart by backend. The ACP agent called ChatGPT is still that.
        assert_eq!(settings.agents.len(), 3);
        assert_eq!(settings.agent, 1);
        assert!(!settings.agents[1].is_chatgpt() && settings.agents[2].is_chatgpt());
        assert_eq!((settings.agents[1].name.as_str(), settings.agents[2].name.as_str()), ("ChatGPT", "OpenAI"));
        assert!(!settings.rename_native(), "nothing of the old names is on a list that never had them");

        // It round-trips, an ACP agent is written as it always was, and a
        // list it was taken off stays without it.
        let written = serde_json::to_value(&settings).unwrap();
        assert!(written["agents"][0].get("backend").is_none());
        assert_eq!(written["agents"][2], serde_json::json!({"name": "OpenAI", "command": "", "args": [], "backend": "chatgpt"}));
        assert!(written.get("agent_renames").is_none());
        let mut again: Settings = serde_json::from_value(written).unwrap();
        assert_eq!(again.agents, settings.agents);
        again.agents.pop();
        again.offer_chatgpt();
        assert_eq!(again.agents.len(), 2);
        // A list that already has an agent called OpenAI gets the provider under a name of its own.
        let mut taken: Settings = serde_json::from_str(r#"{"agents": [{"name": "openai", "command": "my-openai-acp"}]}"#).unwrap();
        taken.offer_chatgpt();
        assert_eq!(taken.agents[1].name, "OpenAI (ChatGPT sign-in)");
    }

    #[test]
    fn an_upgrade_renames_the_native_provider_by_what_it_is_and_nothing_else() {
        // Settings as an earlier build left them: the native provider listed as ChatGPT, between
        // two ACP agents, with picks and last-used agents filed under its name.
        let saved = serde_json::json!({
            "agents": [
                {"name": "Claude Code", "command": "npx", "args": ["-y", "@agentclientprotocol/claude-agent-acp"]},
                {"name": "ChatGPT", "command": "", "args": [], "backend": "chatgpt"},
                {"name": "ChatGPT via Codex", "command": "npx", "args": ["-y", "@agentclientprotocol/codex-acp"]},
            ],
            "offered_chatgpt": true,
            "agent": 1,
            "project_picks": {
                "/work/app": {"ChatGPT": [["model", "gpt-x"]], "ChatGPT via Codex": [["model", "gpt-5"]], "Claude Code": [["model", "opus"]]},
                "": {"ChatGPT": [["model", "gpt-y"]]},
            },
            "project_agents": {"/work/app": "ChatGPT", "/work/lib": "ChatGPT via Codex", "": "Claude Code"},
            "base_picks": {"ChatGPT via Codex": [["model", "gpt-5"]]},
        });
        let mut settings: Settings = serde_json::from_value(saved).unwrap();
        settings.offer_chatgpt();
        assert!(settings.rename_native());
        // One OpenAI provider, where ChatGPT was; every agent in its place, the one in use still in use.
        let names: Vec<&str> = settings.agents.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Claude Code", "OpenAI", "ChatGPT via Codex"]);
        assert_eq!(settings.agents.iter().filter(|a| a.is_chatgpt()).count(), 1);
        assert_eq!(settings.agent, 1);
        assert_eq!(settings.agents[2].command, "npx", "an ACP command with a similar name is untouched");
        assert_eq!(settings.agent_renames, [("ChatGPT".to_string(), "OpenAI".to_string())]);
        // What was filed under its name followed it; what was filed under other names didn't move.
        let app = &settings.project_picks[&PathBuf::from("/work/app")];
        assert_eq!(app.keys().map(String::as_str).collect::<Vec<_>>(), ["ChatGPT via Codex", "Claude Code", "OpenAI"]);
        assert_eq!(app["OpenAI"], [("model".to_string(), "gpt-x".to_string())]);
        assert_eq!(settings.project_picks[&PathBuf::new()]["OpenAI"], [("model".to_string(), "gpt-y".to_string())]);
        assert_eq!(settings.project_agents[&PathBuf::from("/work/app")], "OpenAI");
        assert_eq!(settings.project_agents[&PathBuf::from("/work/lib")], "ChatGPT via Codex");
        assert_eq!(settings.base_picks.keys().map(String::as_str).collect::<Vec<_>>(), ["ChatGPT via Codex"]);
        // Saved as the same backend it always was: the sign-in is found again under the same name.
        assert_eq!(serde_json::to_value(&settings).unwrap()["agents"][1], serde_json::json!({"name": "OpenAI", "command": "", "args": [], "backend": "chatgpt"}));
        // Done once: the next launch finds nothing to rename.
        let mut again: Settings = serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert!(!again.rename_native() && again.agent_renames.is_empty());

        // The names the provider was given when "ChatGPT" was taken are its old names too. An ACP
        // agent called ChatGPT keeps its name and its picks; one called OpenAI keeps its own.
        let crowded = serde_json::json!({
            "agents": [
                {"name": "ChatGPT", "command": "my-acp-agent"},
                {"name": "OpenAI", "command": "my-openai-acp"},
                {"name": "ChatGPT (your plan)", "command": "", "args": [], "backend": "chatgpt"},
                {"name": "My GPT", "command": "", "args": [], "backend": "chatgpt"},
            ],
            "offered_chatgpt": true,
            "project_picks": {"/work/app": {
                "ChatGPT": [["model", "acp-model"]], "OpenAI": [["model", "other-acp-model"]], "ChatGPT (your plan)": [["model", "gpt-x"], ["reasoning_effort", "high"]]}},
            "project_agents": {"/work/app": "ChatGPT"},
        });
        let mut settings: Settings = serde_json::from_value(crowded).unwrap();
        assert!(settings.rename_native());
        let names: Vec<&str> = settings.agents.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["ChatGPT", "OpenAI", "OpenAI (ChatGPT sign-in)", "My GPT"], "a name the person chose is theirs");
        assert_eq!(settings.agent_renames, [("ChatGPT (your plan)".to_string(), "OpenAI (ChatGPT sign-in)".to_string())]);
        let app = &settings.project_picks[&PathBuf::from("/work/app")];
        assert_eq!(app["ChatGPT"], [("model".to_string(), "acp-model".to_string())]);
        assert_eq!(app["OpenAI"], [("model".to_string(), "other-acp-model".to_string())]);
        assert_eq!(app["OpenAI (ChatGPT sign-in)"], [("model".to_string(), "gpt-x".to_string()), ("reasoning_effort".to_string(), "high".to_string())]);
        assert_eq!(settings.project_agents[&PathBuf::from("/work/app")], "ChatGPT", "the ACP agent was the one last used there, and still is");
    }

    #[test]
    fn known_models_are_noted_once_and_follow_a_rename() {
        let mut settings: Settings = serde_json::from_value(serde_json::json!({
            "agents": [{"name": "ChatGPT", "command": "", "args": [], "backend": "chatgpt"}],
            "offered_chatgpt": true,
        }))
        .unwrap();
        let known = KnownModels { setting: "model".into(), models: vec![("gpt-x".into(), "GPT X".into())] };
        assert!(settings.note_models("ChatGPT", known.clone()));
        assert!(!settings.note_models("ChatGPT", known.clone()), "the same list is no news");
        assert!(!settings.note_models("ChatGPT", KnownModels::default()), "an empty list doesn't replace one");
        assert!(settings.rename_native());
        assert_eq!(settings.known_models.get("OpenAI"), Some(&known));
        let again: Settings = serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert_eq!(again.known_models, settings.known_models);
    }

    #[test]
    fn old_settings_default_to_steer_mode() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.follow_up_mode, FollowUpMode::Steer);
    }

    #[test]
    fn activity_defaults_to_summary_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.activity, ActivityMode::Summary);
        let settings = Settings { activity: ActivityMode::Hidden, ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.activity, ActivityMode::Hidden);
    }

    #[test]
    fn projects_read_bare_paths_and_full_entries() {
        let settings: Settings =
            serde_json::from_str(r#"{"projects": ["/a", {"path": "/b", "name": "Bee", "folders": ["/c"]}]}"#).unwrap();
        assert_eq!(settings.projects[0], ProjectEntry { path: "/a".into(), name: None, folders: vec![], key: None, icon: None });
        assert_eq!(settings.projects[1].name.as_deref(), Some("Bee"));
        assert_eq!(settings.projects[1].folders, [PathBuf::from("/c")]);
        let again: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(again.projects, settings.projects);
    }

    #[test]
    fn follow_up_mode_round_trips() {
        let settings = Settings { follow_up_mode: FollowUpMode::Queue, ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.follow_up_mode, FollowUpMode::Queue);
    }

    #[test]
    fn typography_sizes_are_optional_and_round_trip() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.ui_font_size, None);
        assert_eq!(old.mono_font_size, None);

        let settings = Settings { ui_font_size: Some(15.), mono_font_size: Some(14.), ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.ui_font_size, Some(15.));
        assert_eq!(restored.mono_font_size, Some(14.));
    }

    #[test]
    fn indentation_is_optional_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.tab_width, None);
        assert_eq!(old.indent_guides, None);

        let settings = Settings { tab_width: Some(2), indent_guides: Some(false), ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.tab_width, Some(2));
        assert_eq!(restored.indent_guides, Some(false));
    }
}
