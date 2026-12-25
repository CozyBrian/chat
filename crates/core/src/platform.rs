//! The words for the system Chat runs on, so what it says reads right on a
//! Mac, on Windows and on Linux: what the computer is called, where deleted
//! files go, the file manager, and how shortcuts are written.

/// The system's name.
pub const SYSTEM: &str = if cfg!(target_os = "macos") {
    "Mac"
} else if cfg!(windows) {
    "Windows"
} else {
    "Linux"
};

/// This computer, as in "on this Mac" or "on this Windows PC".
pub const COMPUTER: &str = if cfg!(target_os = "macos") {
    "Mac"
} else if cfg!(windows) {
    "Windows PC"
} else {
    "Linux computer"
};

/// Where deleted files go and can be got back from.
pub const TRASH: &str = if cfg!(windows) { "Recycle Bin" } else { "Trash" };

/// The menu item that shows a file in the system's file manager.
pub const REVEAL: &str = if cfg!(target_os = "macos") {
    "Reveal in Finder"
} else if cfg!(windows) {
    "Show in Explorer"
} else {
    "Show in File Manager"
};

/// A shortcut as the system writes it, from a key binding's spelling:
/// `secondary-shift-o` is "⌘ ⇧ O" on a Mac and "Ctrl+Shift+O" elsewhere.
/// `secondary` is ⌘ on a Mac and Ctrl elsewhere, like the bindings.
pub fn keys(spec: &str) -> String {
    let mac = cfg!(target_os = "macos");
    let parts: Vec<String> = spec
        .split(' ')
        .map(|stroke| {
            // "ctrl--" is Ctrl and the minus key: split off the last key first.
            let (mods, key) = match stroke.strip_suffix("--") {
                Some(mods) => (mods, "-"),
                None => stroke.rsplit_once('-').unwrap_or(("", stroke)),
            };
            let mut out: Vec<String> = mods.split('-').filter(|m| !m.is_empty()).map(|m| modifier(m, mac).to_string()).collect();
            out.push(key_name(key, mac));
            out.join(if mac { " " } else { "+" })
        })
        .collect();
    parts.join(" ")
}

/// [`keys`] packed tight, for the right-hand column of a menu: "⌘X" on a Mac.
pub fn menu_keys(spec: &str) -> String {
    let text = keys(spec);
    if cfg!(target_os = "macos") { text.replace(' ', "") } else { text }
}

fn modifier(name: &str, mac: bool) -> &'static str {
    match (name, mac) {
        ("secondary" | "cmd", true) => "⌘",
        ("secondary", false) | ("ctrl", false) => "Ctrl",
        ("cmd", false) => "Win",
        ("ctrl", true) => "⌃",
        ("alt", true) => "⌥",
        ("alt", false) => "Alt",
        ("shift", true) => "⇧",
        ("shift", false) => "Shift",
        ("fn", _) => "Fn",
        _ => "?",
    }
}

fn key_name(key: &str, mac: bool) -> String {
    let named = match (key, mac) {
        ("enter", true) => "↩",
        ("enter", false) => "Enter",
        ("backspace", true) => "⌫",
        ("backspace", false) => "Backspace",
        ("delete", true) => "⌦",
        ("delete", false) => "Delete",
        ("escape", _) => "Esc",
        ("tab", _) => "Tab",
        ("space", _) => "Space",
        ("up", _) => "↑",
        ("down", _) => "↓",
        ("left", _) => "←",
        ("right", _) => "→",
        _ => return key.to_uppercase(),
    };
    named.to_string()
}

/// Text built once from the platform's words, kept for the life of the app,
/// for the places that take a `&'static str`:
/// `text!("Add project · {}", keys("secondary-o"))`.
#[macro_export]
macro_rules! text {
    ($($arg:tt)*) => {{
        static TEXT: ::std::sync::LazyLock<String> = ::std::sync::LazyLock::new(|| {
            #[allow(unused_imports)]
            use $crate::platform::*;
            format!($($arg)*)
        });
        TEXT.as_str()
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_read_as_the_system_writes_them() {
        if cfg!(target_os = "macos") {
            assert_eq!(keys("secondary-shift-o"), "⌘ ⇧ O");
            assert_eq!(menu_keys("secondary-x"), "⌘X");
            assert_eq!(keys("ctrl-`"), "⌃ `");
            assert_eq!(keys("ctrl--"), "⌃ -");
        } else {
            assert_eq!(keys("secondary-shift-o"), "Ctrl+Shift+O");
            assert_eq!(menu_keys("secondary-x"), "Ctrl+X");
            assert_eq!(keys("ctrl-`"), "Ctrl+`");
            assert_eq!(keys("ctrl--"), "Ctrl+-");
            assert_eq!(keys("secondary-enter"), "Ctrl+Enter");
        }
    }
}
