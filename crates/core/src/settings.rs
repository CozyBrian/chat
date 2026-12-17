//! What survives a restart, stored as JSON in Application Support: the projects on
//! the rail and the agents that can be started. No credentials live here; each
//! agent uses whatever sign-in its own CLI already holds.
pub use crate::agent::AgentSpec;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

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
            Self::Manual => "Only with ⌘ S",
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub projects: Vec<ProjectEntry>,
    /// Any command that speaks ACP on stdio can be listed here.
    pub agents: Vec<AgentSpec>,
    /// The agent new threads start with in projects that never picked one:
    /// the last one picked anywhere.
    pub agent: usize,
    #[serde(flatten)]
    pub appearance: Appearance,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_theme: Option<ColorTheme>,
    pub monospace_ui: bool,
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
    /// How messages sent during a running turn are delivered.
    pub follow_up_mode: FollowUpMode,
    /// How thinking and tool calls show in the transcript.
    pub activity: ActivityMode,
    /// What orders the thread list.
    pub thread_sort: ThreadSort,
    /// Whether threads that finish or need an answer out of sight post a
    /// system notification; unset means they do.
    pub notifications: Option<bool>,
    /// Columns per tab stop in code views; unset means the default (4).
    pub tab_width: Option<usize>,
    /// Whether code views draw indent guides; unset means they do.
    pub indent_guides: Option<bool>,
    /// Single clicks in the Files sidebar reuse a preview tab. Enabled by default.
    pub preview_tabs: Option<bool>,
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
    let home = PathBuf::from(std::env::var_os("HOME")?);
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
        settings.migrate_appearance();
        settings.agent = settings.agent.min(settings.agents.len() - 1);
        settings.ui_font_size = settings.ui_font_size.filter(|size| size.is_finite() && (11.0..=16.0).contains(size));
        settings.mono_font_size = settings.mono_font_size.filter(|size| size.is_finite() && (10.0..=16.0).contains(size));
        settings.editor_font_size = settings.editor_font_size.filter(|size| size.is_finite() && (10.0..=16.0).contains(size));
        settings.mono_font_weight = settings.mono_font_weight.filter(|w| (100..=900).contains(w) && w % 100 == 0);
        settings.tab_width = settings.tab_width.filter(|width| (1..=8).contains(width));
        settings.commit_box_height = settings.commit_box_height.filter(|h| h.is_finite() && *h >= COMMIT_BOX_MIN);
        settings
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
