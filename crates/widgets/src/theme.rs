//! Shared semantic colors, carried over from Gitflow: quiet chrome frames a brighter
//! content surface, and tints carry state so color is never the only signal.
use chat_core::settings::{Appearance, AppearanceMode, ColorTheme};
use gpui::*;
use gpui_component::{Theme, ThemeMode};
use std::cell::{Cell, RefCell};

mod presets;

/// The platform's own interface font.
pub const SYSTEM_UI: &str = ".SystemUIFont";
/// The code font when none is chosen: one every install of the system has.
/// Windows has no Menlo; asked for it, GPUI falls back to the proportional
/// interface font, and the terminal's grid no longer lines up.
#[cfg(not(windows))]
pub const DEFAULT_MONO: &str = "Menlo";
#[cfg(windows)]
pub const DEFAULT_MONO: &str = "Consolas";
pub const UI_SIZE: f32 = 13.;
pub const MONO_SIZE: f32 = 12.;

thread_local! {
    /// The interface and code fonts. Kept here rather than passed around because
    /// views read them deep inside list closures that have no `App` to ask;
    /// everything that draws runs on the one UI thread.
    static TYPOGRAPHY: RefCell<(SharedString, SharedString, f32, f32, FontWeight)> =
        RefCell::new((SYSTEM_UI.into(), DEFAULT_MONO.into(), UI_SIZE, MONO_SIZE, FontWeight::NORMAL));
    /// The editor's own font and size, for open files and diffs; unset follows the code font.
    static EDITOR: RefCell<(Option<SharedString>, Option<f32>)> = const { RefCell::new((None, None)) };
    /// The terminal's own font and size; unset follows the code font.
    static TERMINAL: RefCell<(Option<SharedString>, Option<f32>)> = const { RefCell::new((None, None)) };
    static MONOSPACE_UI: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy)]
struct Gradient {
    angle: f32,
    from: u32,
    to: u32,
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    glass: bool,
    gradient: Option<Gradient>,
    /// Plain code, in One Dark's or One Light's foreground.
    pub code: u32,
    pub background: u32,
    pub chrome: u32,
    pub panel: u32,
    pub border: u32,
    pub row_border: u32,
    pub text: u32,
    pub muted: u32,
    pub quiet: u32,
    pub blue: u32,
    pub green: u32,
    pub amber: u32,
    /// Work in progress: a project whose agent is running.
    pub orange: u32,
    pub red: u32,
    /// Slash commands in the composer.
    pub pink: u32,
    /// Thread text quoted in the message being written.
    pub rose: u32,
    pub selected: u32,
    pub hover: u32,
    pub primary_text: u32,
    pub blue_tint: u32,
    pub green_tint: u32,
    pub amber_tint: u32,
    pub red_tint: u32,
    pub popover: u32,
    pub popover_hover: u32,
    pub popover_border: u32,
    /// Large areas of state color (usage meters), lighter than the text colors in light mode.
    pub fill_blue: u32,
    pub fill_amber: u32,
    pub fill_red: u32,
    /// Project colors for the rail, cycled per project.
    pub lanes: [u32; 8],
}
impl Global for Palette {}

struct ActiveTheme(Appearance, bool);
impl Global for ActiveTheme {}

impl Palette {
    /// A palette without the app's settings, for tests of what's drawn with it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(dark: bool) -> Self {
        Self::new(dark)
    }
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                glass: false,
                gradient: None,
                code: 0xabb2bf,
                background: 0x24272d,
                chrome: 0x2b2e35,
                panel: 0x2f333a,
                border: 0x3a3e47,
                row_border: 0x31353c,
                text: 0xdcdfe4,
                muted: 0x959ba6,
                quiet: 0x6c727d,
                blue: 0x74ade8,
                green: 0x98c379,
                amber: 0xe5c07b,
                orange: 0xf0883e,
                red: 0xe06c75,
                pink: 0xf472b6,
                rose: 0xfb7185,
                selected: 0x2f3d52,
                hover: 0x33373f,
                primary_text: 0x1e2127,
                blue_tint: 0x2a3647,
                green_tint: 0x2c3a2e,
                amber_tint: 0x3b3427,
                red_tint: 0x3e2b2f,
                popover: 0x2e3138,
                popover_hover: 0x3b3f48,
                popover_border: 0x434852,
                fill_blue: 0x74ade8,
                fill_amber: 0xe5c07b,
                fill_red: 0xe06c75,
                lanes: [
                    0x74ade8, 0xc678dd, 0x98c379, 0xe5c07b, 0xe06c75, 0x56b6c2, 0xd19a66, 0xa0a8f0,
                ],
            }
        } else {
            Self {
                dark: false,
                glass: false,
                gradient: None,
                code: 0x383a42,
                background: 0xfcfcfc,
                chrome: 0xf3f3f4,
                panel: 0xf6f6f7,
                border: 0xe0e0e3,
                row_border: 0xededef,
                text: 0x404249,
                muted: 0x76787f,
                quiet: 0xa2a4aa,
                blue: 0x2f6fde,
                green: 0x3b7d3e,
                amber: 0xa86a00,
                orange: 0xd9620f,
                red: 0xc2414b,
                pink: 0xdb2777,
                rose: 0xe11d48,
                selected: 0xe2e8f1,
                hover: 0xebebed,
                primary_text: 0xffffff,
                blue_tint: 0xe7effc,
                green_tint: 0xe8f3e9,
                amber_tint: 0xfbf3e3,
                red_tint: 0xfbe9ea,
                popover: 0xf5f5f6,
                popover_hover: 0xe5e5e8,
                popover_border: 0xd8d8dc,
                fill_blue: 0x7fa9ef,
                fill_amber: 0xf0c36a,
                fill_red: 0xec8a91,
                lanes: [
                    0x2f6fde, 0x8a3fc7, 0x3b8a3e, 0xb07800, 0xc2414b, 0x1f8a99, 0xc0601a, 0x5b62c9,
                ],
            }
        }
    }
    pub fn lane(&self, i: usize) -> u32 {
        self.lanes[i % self.lanes.len()]
    }

    /// The backdrop of a main pane. Controls still use solid semantic colors.
    pub fn surface_bg(&self) -> Background {
        match self.gradient {
            Some(g) => linear_gradient(g.angle, linear_color_stop(rgb(g.from), 0.), linear_color_stop(rgb(g.to), 1.)),
            None => rgb(self.background).into(),
        }
    }

    pub fn glass(&self) -> bool {
        self.glass
    }

    pub fn glass_window_bg(&self) -> Hsla {
        Hsla::from(rgb(self.chrome)).opacity(0.78)
    }

    pub fn shell_bg(&self) -> Hsla {
        if self.glass { transparent_black() } else { rgb(self.chrome).into() }
    }

    pub fn glass_pane_bg(&self) -> Background {
        let tint = |color| Hsla::from(rgb(color)).opacity(0.5);
        match self.gradient {
            Some(g) => linear_gradient(g.angle, linear_color_stop(tint(g.from), 0.), linear_color_stop(tint(g.to), 1.)),
            None => tint(self.background).into(),
        }
    }
}

pub fn palette(cx: &App) -> Palette {
    *cx.global::<Palette>()
}
pub fn ui_font() -> SharedString {
    TYPOGRAPHY.with_borrow(|t| if MONOSPACE_UI.get() { t.1.clone() } else { t.0.clone() })
}
pub fn mono() -> SharedString {
    TYPOGRAPHY.with_borrow(|t| t.1.clone())
}
pub fn ui_size() -> f32 {
    TYPOGRAPHY.with_borrow(|t| t.2)
}
pub fn mono_size() -> f32 {
    TYPOGRAPHY.with_borrow(|t| t.3)
}
/// The code font's weight.
pub fn mono_weight() -> FontWeight {
    TYPOGRAPHY.with_borrow(|t| t.4)
}
/// The code font at its chosen weight, for shaping text runs.
pub fn mono_font() -> Font {
    Font { weight: mono_weight(), ..font(mono()) }
}

/// The font open files and diffs are set in: the editor's own, else the code font.
pub fn editor_family() -> SharedString {
    EDITOR.with_borrow(|e| e.0.clone()).unwrap_or_else(mono)
}
pub fn editor_size() -> f32 {
    EDITOR.with_borrow(|e| e.1).unwrap_or_else(mono_size)
}
/// A line of an open file, growing with the editor's size; never tighter than
/// the 19px it has at the default.
pub fn editor_line_height() -> f32 {
    (editor_size() * 1.6).round().max(19.)
}

/// The font terminals are set in: the terminal's own, else the code font.
pub fn terminal_family() -> SharedString {
    TERMINAL.with_borrow(|t| t.0.clone()).unwrap_or_else(mono)
}
pub fn terminal_size() -> f32 {
    TERMINAL.with_borrow(|t| t.1).unwrap_or_else(mono_size)
}
/// The terminal's font at the code font's weight, for shaping text runs.
pub fn terminal_font() -> Font {
    Font { weight: mono_weight(), ..font(terminal_family()) }
}
/// A terminal row, growing with the terminal's size; never tighter than the
/// 20px it has at the default.
pub fn terminal_line_height() -> f32 {
    (terminal_size() * 5. / 3.).round().max(20.)
}

/// Set an element in the code font, at its chosen weight.
pub trait MonoText: Styled + Sized {
    fn mono_font(self) -> Self {
        self.font_family(mono()).font_weight(mono_weight())
    }
    /// The editor's font and size, at the code font's weight.
    fn editor_font(self) -> Self {
        self.font_family(editor_family()).font_weight(mono_weight()).text_size(px(editor_size()))
    }
}
impl<T: Styled> MonoText for T {}
/// Scale a deliberately smaller or larger interface label with the selected base size.
pub fn scaled_ui(size: f32) -> f32 {
    size * ui_size() / UI_SIZE
}
/// Scale code and chip labels with the selected monospace base size.
pub fn scaled_mono(size: f32) -> f32 {
    size * mono_size() / MONO_SIZE
}

/// Switch fonts, their base sizes and the code font's weight; `None` means the default. Every window redraws with them.
pub fn set_fonts(ui: Option<&str>, mono: Option<&str>, ui_size: Option<f32>, mono_size: Option<f32>, mono_weight: Option<u16>, monospace_ui: bool, cx: &mut App) {
    let (ui, mono) = (SharedString::from(ui.unwrap_or(SYSTEM_UI).to_string()), SharedString::from(mono.unwrap_or(DEFAULT_MONO).to_string()));
    let weight = mono_weight.map_or(FontWeight::NORMAL, |w| FontWeight(w as f32));
    TYPOGRAPHY.with_borrow_mut(|t| *t = (ui, mono, ui_size.unwrap_or(UI_SIZE), mono_size.unwrap_or(MONO_SIZE), weight));
    MONOSPACE_UI.set(monospace_ui);
    let t = Theme::global_mut(cx);
    t.font_family = ui_font();
    t.mono_font_family = self::mono();
    // Component chrome is based on a 15px rem while workspace copy is 13px.
    t.font_size = px(self::ui_size() + 2.);
    t.mono_font_size = px(self::mono_size());
    cx.refresh_windows();
}

/// Switch the editor's font and size; `None` follows the code font.
pub fn set_editor_font(family: Option<&str>, size: Option<f32>, cx: &mut App) {
    EDITOR.with_borrow_mut(|e| *e = (family.map(|f| SharedString::from(f.to_string())), size));
    cx.refresh_windows();
}

/// Switch the terminal's font and size; `None` follows the code font.
pub fn set_terminal_font(family: Option<&str>, size: Option<f32>, cx: &mut App) {
    TERMINAL.with_borrow_mut(|t| *t = (family.map(|f| SharedString::from(f.to_string())), size));
    cx.refresh_windows();
}

/// Read the actual window appearance on startup and whenever macOS changes it.
pub fn sync(window: &mut Window, cx: &mut App) {
    apply(window.appearance(), cx);
    sync_backdrop(window, cx);
    window.refresh();
}

pub fn init(cx: &mut App) {
    apply(cx.window_appearance(), cx);
}

pub fn set_appearance(appearance: Appearance, glass: bool, window: &Window, cx: &mut App) {
    cx.set_global(ActiveTheme(appearance, glass));
    apply(window.appearance(), cx);
    sync_backdrop(window, cx);
    cx.refresh_windows();
}

fn sync_backdrop(window: &Window, cx: &App) {
    window.set_background_appearance(if palette(cx).glass() {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    });
}

pub fn preview_palette(theme: ColorTheme) -> Palette {
    presets::palette(theme, theme.is_dark())
}

pub fn resolved_dark(mode: AppearanceMode, appearance: WindowAppearance) -> bool {
    // `CHAT_THEME=dark` or `light` pins the appearance, for checking the other one.
    match mode {
        AppearanceMode::Dark => true,
        AppearanceMode::Light => false,
        AppearanceMode::System => match std::env::var("CHAT_THEME").as_deref() {
            Ok("dark") => true,
            Ok("light") => false,
            _ => ThemeMode::from(appearance).is_dark(),
        },
    }
}

fn apply(appearance: WindowAppearance, cx: &mut App) {
    let (selection, glass) = cx.try_global::<ActiveTheme>().map_or((Appearance::default(), false), |active| (active.0, active.1));
    let dark = resolved_dark(selection.appearance_mode, appearance);
    let mut p = presets::palette(selection.palette(dark), dark);
    p.glass = cfg!(target_os = "macos") && dark && glass;
    Theme::change(if p.dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    cx.set_global(p);
    let c = |v: u32| -> Hsla { rgb(v).into() };
    let t = Theme::global_mut(cx);
    // GPUI Component sizes controls in rem, and Root sets rem to this value.
    t.font_size = px(ui_size() + 2.);
    t.font_family = ui_font();
    t.mono_font_family = mono();
    t.mono_font_size = px(mono_size());
    t.radius = px(5.);
    t.radius_lg = px(8.);
    t.shadow = false;
    // GPUI Component's Root paints this under the workspace. Leave that fill
    // clear in Glass mode so the window's native blur can show through.
    t.background = if p.glass { transparent_black() } else { c(p.background) };
    t.foreground = c(p.text);
    t.border = c(p.border);
    t.input = c(p.border);
    t.muted = c(p.chrome);
    t.muted_foreground = c(p.muted);
    t.primary = c(p.blue);
    t.primary_foreground = c(p.primary_text);
    t.primary_hover = c(p.blue).opacity(0.9);
    t.primary_active = c(p.blue).opacity(0.8);
    t.secondary = c(p.panel);
    t.secondary_foreground = c(p.text);
    t.secondary_hover = c(p.hover);
    t.secondary_active = c(p.border);
    t.accent = c(p.hover);
    t.accent_foreground = c(p.text);
    t.selection = c(p.selected);
    t.caret = c(p.blue);
    t.popover = c(p.popover);
    t.popover_foreground = c(p.text);
    t.ring = c(p.blue);
    t.link = c(p.blue);
    t.title_bar = c(p.chrome);
    t.title_bar_border = c(p.border);
    t.list_active = c(p.selected);
    t.list_active_border = c(p.selected);
    t.list_hover = c(p.hover);
    t.scrollbar = c(p.background).opacity(0.);
    t.scrollbar_thumb = c(p.quiet).opacity(0.45);
    t.scrollbar_thumb_hover = c(p.quiet).opacity(0.7);
    // The file editor colours code as the read-only views do.
    t.highlight_theme = crate::syntax::editor_theme(p.dark);
}
