//! The interface's self-contained pieces: theme and fonts, menus, syntax
//! highlighting, text selection, the terminal and small building blocks. Its
//! own crate so editing the workspace doesn't recompile them.
pub mod surface_motion;
pub mod composer;
pub mod file_kind;
pub mod md;
pub mod mermaid;
pub mod mention;
pub mod menu;
pub mod retro_mac;
pub mod search;
pub mod select;
pub mod syntax;
pub mod terminal;
pub mod theme;
pub mod ui;

use chat_core::{agent, icons, model};

/// A rendering boundary that can pick up new code without replacing the view.
#[cfg(all(debug_assertions, feature = "hot-reload"))]
pub use subsecond::call as hot_render;

#[cfg(not(all(debug_assertions, feature = "hot-reload")))]
pub fn hot_render<T>(draw: impl FnOnce() -> T) -> T {
    draw()
}
