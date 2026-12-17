use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearanceMode {
    #[default]
    System,
    Light,
    Dark,
}

impl AppearanceMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// Light and dark palettes are remembered independently, including in System mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub appearance_mode: AppearanceMode,
    pub light_theme_preset: ColorTheme,
    pub theme_preset: ColorTheme,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            appearance_mode: AppearanceMode::System,
            light_theme_preset: ColorTheme::CrispLight,
            theme_preset: ColorTheme::DraculaSoft,
        }
    }
}

impl Appearance {
    pub fn palette(self, dark: bool) -> ColorTheme {
        let defaults = Self::default();
        if dark && ColorTheme::DARK.contains(&self.theme_preset) {
            self.theme_preset
        } else if !dark && ColorTheme::LIGHT.contains(&self.light_theme_preset) {
            self.light_theme_preset
        } else if dark {
            defaults.theme_preset
        } else {
            defaults.light_theme_preset
        }
    }

    pub fn select(&mut self, theme: ColorTheme, was_dark: bool) {
        if theme == ColorTheme::System {
            self.appearance_mode = AppearanceMode::System;
        } else if theme.is_dark() {
            self.theme_preset = theme;
            if !was_dark {
                self.appearance_mode = AppearanceMode::Dark;
            }
        } else {
            self.light_theme_preset = theme;
            if was_dark {
                self.appearance_mode = AppearanceMode::Light;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorTheme {
    #[default]
    System,
    ChatLight,
    ChatDark,
    DraculaSoft,
    #[serde(alias = "opencode")]
    OpenCode,
    Ink,
    CatppuccinMocha,
    TokyoNight,
    GruvboxDark,
    RosePine,
    FlexokiDark,
    OneDark,
    Midnight,
    Nord,
    Kanagawa,
    Aurora,
    Dusk,
    Cosmos,
    Ember,
    #[serde(alias = "github_dark")]
    GitHubDark,
    CrispLight,
    Paper,
    CatppuccinLatte,
    GruvboxLight,
    TokyoNightDay,
    RosePineDawn,
    FlexokiLight,
    OneLight,
    NordLight,
    MorningMist,
    Apricot,
    Matcha,
}

impl ColorTheme {
    pub fn is_dark(self) -> bool {
        Self::DARK.contains(&self)
    }

    pub const LIGHT: &[Self] = &[
        Self::ChatLight,
        Self::CrispLight,
        Self::Paper,
        Self::CatppuccinLatte,
        Self::GruvboxLight,
        Self::TokyoNightDay,
        Self::RosePineDawn,
        Self::FlexokiLight,
        Self::OneLight,
        Self::NordLight,
        Self::MorningMist,
        Self::Apricot,
        Self::Matcha,
    ];

    pub const DARK: &[Self] = &[
        Self::ChatDark,
        Self::DraculaSoft,
        Self::OpenCode,
        Self::Ink,
        Self::CatppuccinMocha,
        Self::TokyoNight,
        Self::GruvboxDark,
        Self::RosePine,
        Self::FlexokiDark,
        Self::OneDark,
        Self::Midnight,
        Self::Nord,
        Self::Kanagawa,
        Self::Aurora,
        Self::Dusk,
        Self::Cosmos,
        Self::Ember,
        Self::GitHubDark,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::ChatLight => "Chat Light",
            Self::ChatDark => "Chat Dark",
            Self::DraculaSoft => "Dracula Soft",
            Self::OpenCode => "OpenCode",
            Self::Ink => "Ink",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::TokyoNight => "Tokyo Night",
            Self::GruvboxDark => "Gruvbox Dark",
            Self::RosePine => "Rosé Pine",
            Self::FlexokiDark => "Flexoki Dark",
            Self::OneDark => "One Dark",
            Self::Midnight => "Midnight",
            Self::Nord => "Nord",
            Self::Kanagawa => "Kanagawa",
            Self::Aurora => "Aurora",
            Self::Dusk => "Dusk",
            Self::Cosmos => "Cosmos",
            Self::Ember => "Ember",
            Self::GitHubDark => "GitHub Dark",
            Self::CrispLight => "Crisp Light",
            Self::Paper => "Paper",
            Self::CatppuccinLatte => "Catppuccin Latte",
            Self::GruvboxLight => "Gruvbox Light",
            Self::TokyoNightDay => "Tokyo Night Day",
            Self::RosePineDawn => "Rosé Pine Dawn",
            Self::FlexokiLight => "Flexoki Light",
            Self::OneLight => "One Light",
            Self::NordLight => "Nord Light",
            Self::MorningMist => "Morning Mist",
            Self::Apricot => "Apricot",
            Self::Matcha => "Matcha",
        }
    }
}
