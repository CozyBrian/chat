// Release builds on Windows are GUI apps: no terminal window opens beside Chat.
// Debug builds keep the console for logs.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// The non-UI half lives in crates/core; re-exported here so `crate::agent`
// and friends keep resolving across the app.
use chat_core::{
    agent, canvas, chatgpt, copy, editors, git, git_watch, graph, icons, lsp, mcp, missions, model, native_tools, notify, pasteboard, project_icon, rank, reap,
    remote,
    settings, stats, store, task, thread_tool, worktree_tool,
};
use chat_widgets::{menu, theme};
mod build_cache;
mod dialog;
mod hot_reload;
mod keep_awake;
mod voice;
mod workspace;
use gpui::*;
use gpui_component::{Root, TitleBar};
use workspace::*;

/// Keys with `secondary-` (⌘ on the Mac, Ctrl elsewhere) made explicit:
/// GPUI 0.3's `KeyBinding::new` takes only explicit modifiers. Made once, at
/// launch, so the few leaked strings are nothing.
fn shortcut(keys: &'static str) -> &'static str {
    let explicit = if cfg!(target_os = "macos") { "cmd-" } else { "ctrl-" };
    Box::leak(keys.replace("secondary-", explicit).into_boxed_str())
}

/// The app's keys, shared with the tests that drive it.
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(shortcut("secondary-b"), ToggleThreads, None),
        KeyBinding::new(shortcut("secondary-alt-b"), ToggleSide, None),
        KeyBinding::new(shortcut("secondary-n"), NewThread, None),
        KeyBinding::new(shortcut("secondary-shift-n"), NewWindow, None),
        KeyBinding::new(shortcut("secondary-o"), AddProject, None),
        KeyBinding::new(shortcut("secondary-w"), CloseTab, None),
        KeyBinding::new(shortcut("secondary-s"), Save, None),
        KeyBinding::new(shortcut("secondary-shift-]"), NextTab, None),
        KeyBinding::new(shortcut("secondary-shift-["), PreviousTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new(shortcut("secondary-1"), ShowContext, None),
        KeyBinding::new(shortcut("secondary-2"), ShowChanges, None),
        KeyBinding::new(shortcut("secondary-3"), ShowFiles, None),
        KeyBinding::new(shortcut("secondary-4"), ShowIntegrations, None),
        KeyBinding::new(shortcut("secondary-5"), ShowServers, None),
        KeyBinding::new("ctrl-`", OpenTerminal, None),
        KeyBinding::new(shortcut("secondary-shift-t"), OpenTerminal, None),
        KeyBinding::new(shortcut("secondary-shift-b"), OpenBrowser, None),
        KeyBinding::new("enter", Submit, Some("Composer > Input")),
        // Dictation: the key starts and ticks; Escape cancels while recording
        // and otherwise passes on to the input.
        KeyBinding::new("ctrl-space", ToggleVoice, Some("Composer > Input")),
        KeyBinding::new("escape", CancelVoice, Some("Composer > Input")),
        // While dictating, the composer is read-only: only these keys are bound.
        KeyBinding::new("enter", Submit, Some("Composer > Dictation")),
        KeyBinding::new("ctrl-space", ToggleVoice, Some("Composer > Dictation")),
        KeyBinding::new("escape", CancelVoice, Some("Composer > Dictation")),
        // What an agent is waiting to be told: yes, or no. With nothing asked, ⌘. stops the turn.
        KeyBinding::new(shortcut("secondary-enter"), ApproveWaiting, None),
        KeyBinding::new(shortcut("secondary-enter"), ApproveWaiting, Some("Composer > Input")),
        KeyBinding::new(shortcut("secondary-."), DeclineOrStop, None),
        KeyBinding::new(shortcut("secondary-shift-e"), ToggleEffort, None),
        KeyBinding::new(shortcut("secondary-shift-e"), ToggleEffort, Some("Composer > Input")),
        KeyBinding::new(shortcut("secondary-."), DeclineOrStop, Some("Composer > Input")),
        KeyBinding::new(
            "shift-enter",
            gpui_component::input::Enter { secondary: false, shift: true },
            Some("Composer > Input"),
        ),
        // A waiting question card: choose, move between questions, send or skip.
        KeyBinding::new("up", AskUp, Some("Ask")),
        KeyBinding::new("down", AskDown, Some("Ask")),
        KeyBinding::new("space", AskPick, Some("Ask")),
        KeyBinding::new("enter", AskPick, Some("Ask")),
        KeyBinding::new("tab", AskNext, Some("Ask")),
        KeyBinding::new("shift-tab", AskPrevious, Some("Ask")),
        KeyBinding::new(shortcut("secondary-enter"), AskSubmit, Some("Ask")),
        KeyBinding::new("escape", AskSkip, Some("Ask")),
        KeyBinding::new(shortcut("secondary-,"), OpenPreferences, None),
        KeyBinding::new(shortcut("secondary-l"), AddToChat, None),
        KeyBinding::new("f12", GoToDefinition, None),
        KeyBinding::new("shift-f12", FindReferences, None),
        KeyBinding::new("ctrl--", GoBack, None),
        KeyBinding::new("ctrl-shift--", GoForward, None),
        KeyBinding::new(shortcut("secondary-q"), Quit, None),
        // Find in the thread, or in the file showing: over the composer too,
        // where the input would take ⌘ F.
        KeyBinding::new(shortcut("secondary-f"), Find, None),
        KeyBinding::new(shortcut("secondary-f"), Find, Some("Composer > Input")),
        KeyBinding::new(shortcut("secondary-f"), Find, Some("ThreadFind > Input")),
        KeyBinding::new("enter", FindNext, Some("ThreadFind > Input")),
        KeyBinding::new("shift-enter", FindPrevious, Some("ThreadFind > Input")),
        KeyBinding::new(shortcut("secondary-g"), FindNext, None),
        KeyBinding::new(shortcut("secondary-shift-g"), FindPrevious, None),
        KeyBinding::new("escape", CloseFind, Some("ThreadFind > Input")),
        // Find a file by name, on the Files page.
        KeyBinding::new(shortcut("secondary-shift-o"), FindInFiles, None),
        KeyBinding::new("enter", OpenFound, Some("FileFind > Input")),
        KeyBinding::new("up", FoundUp, Some("FileFind > Input")),
        KeyBinding::new("down", FoundDown, Some("FileFind > Input")),
        KeyBinding::new("escape", CloseFileFind, Some("FileFind > Input")),
        // Search across the project's files, in a tab of its own.
        KeyBinding::new(shortcut("secondary-shift-f"), SearchProject, None),
        KeyBinding::new(shortcut("secondary-shift-f"), SearchProject, Some("Composer > Input")),
        KeyBinding::new(shortcut("alt-secondary-c"), SearchCase, Some("ProjectSearch")),
        KeyBinding::new(shortcut("alt-secondary-w"), SearchWord, Some("ProjectSearch")),
        KeyBinding::new(shortcut("alt-secondary-x"), SearchRegex, Some("ProjectSearch")),
        KeyBinding::new(shortcut("alt-secondary-r"), SearchReplace, Some("ProjectSearch")),
        KeyBinding::new(shortcut("alt-secondary-f"), SearchFilters, Some("ProjectSearch")),
        KeyBinding::new("up", SearchUp, Some("ProjectSearchQuery > Input")),
        KeyBinding::new("down", SearchDown, Some("ProjectSearchQuery > Input")),
        KeyBinding::new("enter", SearchPick, Some("ProjectSearchQuery > Input")),
        KeyBinding::new("enter", SearchReplaceAll, Some("ProjectSearchReplace > Input")),
        KeyBinding::new(shortcut("secondary-enter"), SearchReplaceAll, Some("ProjectSearch")),
        // The ⌘ K panel: tabs, threads, projects and commands in one list.
        KeyBinding::new(shortcut("secondary-k"), OpenLauncher, None),
        // Off the Mac a terminal sends Ctrl K to the shell; Ctrl Shift K still opens it.
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-k", OpenLauncher, Some("Terminal")),
        KeyBinding::new(shortcut("secondary-t"), OpenThemePicker, Some("Launcher")),
        KeyBinding::new(shortcut("secondary-t"), OpenThemePicker, Some("Launcher > Input")),
        KeyBinding::new(shortcut("secondary-t"), GoToSymbol, None),
        KeyBinding::new(shortcut("secondary-r"), GoToSymbolInFile, None),
        KeyBinding::new("enter", LauncherPick, Some("Launcher > Input")),
        KeyBinding::new("up", LauncherUp, Some("Launcher > Input")),
        KeyBinding::new("down", LauncherDown, Some("Launcher > Input")),
        KeyBinding::new("escape", CloseLauncher, Some("Launcher > Input")),
    ]
}

/// Keep what a panic says in `crash.log` beside the settings, then panic as
/// usual. A release build on Windows has no console to print it to, and a
/// panic where it can't unwind (in a window procedure) aborts the app, so
/// without this a crash leaves nothing to go on.
fn log_panics() {
    let Some(path) = settings::dir().map(|d| d.join("crash.log")) else { return };
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        // The last crash or so is what's wanted: start over once it's big.
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
            let _ = std::fs::remove_file(&path);
        }
        if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let thread = std::thread::current();
            let _ = writeln!(
                log,
                "{} Chat {} panicked on thread {}: {info}\n{}\n",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                env!("CARGO_PKG_VERSION"),
                thread.name().unwrap_or("unnamed"),
                std::backtrace::Backtrace::force_capture()
            );
        }
        default(info);
    }));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(worktree_tool::FLAG) {
        worktree_tool::serve(&args[1..]);
        return;
    }
    // Windows: no console window of its own, so give the programs it starts a hidden one.
    chat_core::console::hide();
    log_panics();
    // Windows: GPUI draws through DirectComposition by default, on a layer
    // above the window's child windows, which hides the browser tab's
    // WebView2 (a child window) behind it. Drawn to the window itself, child
    // windows show over it as usual. Chat's window is opaque, so nothing
    // else changes. Read as the platform starts, before any other thread.
    #[cfg(windows)]
    if std::env::var_os("GPUI_DISABLE_DIRECT_COMPOSITION").is_none() {
        // SAFETY: nothing else runs yet to read the environment meanwhile.
        unsafe { std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "1") };
    }
    chat_core::raise_open_files();
    // The login shell's PATH takes a moment; find it before anything needs it.
    chat_core::agent::warm_shell_path();
    let app = gpui_platform::application().with_assets(icons::Assets);
    // Files opened with Chat from Finder (its Open With menu, or dropped on
    // the Dock icon) arrive here, before the app is up when they launched it.
    let (opened, mut to_open) = futures::channel::mpsc::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = opened.unbounded_send(urls);
    });
    app.run(move |cx| {
        #[cfg(all(debug_assertions, feature = "hot-reload"))]
        hot_reload::connect(cx);
        gpui_component::init(cx);
        theme::init(cx);
        dialog::install(cx);
        cx.bind_keys(key_bindings());
        // After the app's keys: a context-free binding ties with the deepest
        // context, and the later one wins, so the terminal's ⌘ F must come last.
        workspace::init_terminal_keys(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &About, _| show_about());
        // Nothing the app started outlives it: agents, what they ran, language
        // servers, shells. Signals that end it get the same treatment.
        reap::on_signals();
        cx.on_app_quit(|_| {
            worktree_tool::cleanup();
            chat_core::mcp::registry().shutdown();
            native_tools::stop_jobs();
            reap::all();
            async {}
        })
        .detach();
        cx.set_menus(app_menus(settings::Settings::load().word_wrap));
        let workspace = open_main_window(cx);
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some(urls) = to_open.next().await {
                let paths: Vec<_> = urls.iter().filter_map(|u| file_path(u)).collect();
                let _ = cx.update(|cx| {
                    let workspace = workspace.borrow().clone();
                    for path in paths {
                        if path.is_dir() {
                            // `chat .` from a terminal: open the folder as a project.
                            let _ = workspace.update(cx, |s, cx| s.open_folder(path, cx));
                        } else if path.is_file() {
                            let _ = workspace.update(cx, |s, cx| s.open_detached(path, cx));
                        }
                    }
                    cx.activate(true);
                });
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

/// The menu bar; Word Wrap carries a check while it's on.
pub fn app_menus(word_wrap: bool) -> Vec<Menu> {
    vec![
        Menu {
            name: "Chat".into(),
            disabled: false,
            items: vec![
                MenuItem::action("About Chat", About),
                MenuItem::separator(),
                MenuItem::action("Preferences…", OpenPreferences),
                MenuItem::separator(),
                MenuItem::action("Quit Chat", Quit),
            ],
        },
        Menu {
            name: "File".into(),
            disabled: false,
            items: vec![
                MenuItem::action("New Thread", NewThread),
                MenuItem::action("Open Claude Code Session…", OpenClaudeSessions),
                MenuItem::action("New Window", NewWindow),
                MenuItem::action("Add Project…", AddProject),
                MenuItem::action("Open Terminal", OpenTerminal),
                MenuItem::action("Open Browser", OpenBrowser),
                MenuItem::separator(),
                MenuItem::action("Save", Save),
                MenuItem::action("Close Tab", CloseTab),
            ],
        },
        Menu {
            name: "View".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Context", ShowContext),
                MenuItem::action("Changes", ShowChanges),
                MenuItem::action("Files", ShowFiles),
                MenuItem::action("Integrations", ShowIntegrations),
                MenuItem::action("Servers", ShowServers),
                MenuItem::separator(),
                MenuItem::action("Toggle Threads", ToggleThreads),
                MenuItem::action("Toggle Side Panel", ToggleSide),
                MenuItem::action("Word Wrap", ToggleWordWrap).checked(word_wrap),
                MenuItem::separator(),
                MenuItem::action("Next Tab", NextTab),
                MenuItem::action("Previous Tab", PreviousTab),
            ],
        },
    ]
}

/// macOS's own About panel: the icon, the name, and `Version 0.1.0 (dd7a422)`
/// with the commit the build was made from, when there was one.
#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)] // objc's macros test cfgs of their own.
fn show_about() {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};
    type Id = *mut Object;
    let commit: String = env!("CHAT_COMMIT").chars().take(7).collect();
    // SAFETY: AppKit's objects, on the main thread, where actions run.
    unsafe {
        let string = |s: &str| -> Id {
            let s = std::ffi::CString::new(s).unwrap_or_default();
            msg_send![class!(NSString), stringWithUTF8String: s.as_ptr()]
        };
        let options: Id = msg_send![class!(NSMutableDictionary), dictionary];
        let put = |key: &str, value: &str| {
            let _: () = msg_send![options, setObject: string(value) forKey: string(key)];
        };
        put("ApplicationName", "Chat");
        put("ApplicationVersion", env!("CARGO_PKG_VERSION"));
        // AppKit shows the bundle's build number in parentheses unless this
        // replaces it; an empty one leaves just the version.
        put("Version", &commit);
        put("Copyright", "A better vibe code IDE, I promise\n© 2026 De-Great Yartey");
        let app: Id = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, activateIgnoringOtherApps: true];
        let _: () = msg_send![app, orderFrontStandardAboutPanelWithOptions: options];
    }
}

#[cfg(not(target_os = "macos"))]
fn show_about() {}

/// The main window, around the workspace it returns. Windows open on a later
/// turn of the loop since GPUI 0.3, so the workspace is there once it has.
fn open_main_window(cx: &mut App) -> std::rc::Rc<std::cell::RefCell<WeakEntity<Workspace>>> {
    let workspace = std::rc::Rc::new(std::cell::RefCell::new(WeakEntity::new_invalid()));
    let made = workspace.clone();
    let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
    let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitleBar::title_bar_options()),
                window_min_size: Some(size(px(980.), px(600.))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Chat");
                theme::sync(window, cx);
                window.observe_window_appearance(theme::sync).detach();
                let view = cx.new(|cx| Workspace::new(window, cx));
                *made.borrow_mut() = view.downgrade();
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
    cx.spawn(async move |_| opened.await.expect("Could not open Chat window")).detach();
    workspace
}

/// The path in a `file://` URL, its escapes undone.
fn file_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // Past any host (`localhost`, usually none), at the path's first slash.
    let rest = &rest[rest.find('/')?..];
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(a), Some(b)) = (bytes.get(i + 1).and_then(|&b| hex(b)), bytes.get(i + 2).and_then(|&b| hex(b)))
        {
            out.push((a * 16 + b) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(std::ffi::OsString::from_vec(out).into())
    }
    #[cfg(not(unix))]
    {
        Some(chat_core::paths::from_url_path(&String::from_utf8_lossy(&out)))
    }
}

#[cfg(test)]
mod open_url_tests {
    #[test]
    fn reads_file_urls() {
        assert_eq!(super::file_path("file:///Users/me/a%20b/main.rs"), Some("/Users/me/a b/main.rs".into()));
        assert_eq!(super::file_path("file://localhost/tmp/x%C3%A9.txt"), Some("/tmp/xé.txt".into()));
        assert_eq!(super::file_path("https://example.com/x"), None);
    }
}
