//! The workspace driven as a person would drive it, against a real language
//! server: clicks, ⌘-hover, ⌘-click, keys and diffs, on a small Rust project
//! with tabs, a non-ASCII name and an uncommitted change. Runs only where
//! rust-analyzer is installed.
// Not `super::*`: gpui's own `test` attribute would shadow the built-in one.
use super::panes::{LineKind, LineSource};
use super::{TabKind, Workspace, lsp};
use gpui::{AppContext as _, Context, Entity, Modifiers, MouseButton, MouseDownEvent, Pixels, Point, TestAppContext, VisualTestContext, point, px};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

#[cfg(unix)]
mod voice;

const COMMITTED_MAIN: &str = "mod util;\n\nfn main() {\n\tlet total = util::twice(21);\n\tlet unused = util::twice(1);\n\tlet café = total + 1;\n\tprintln!(\"{total} {café}\");\n}\n";
/// The working copy: `unused` removed, `again` added.
const MAIN: &str = "mod util;\n\nfn main() {\n\tlet total = util::twice(21);\n\tlet café = total + 1;\n\tlet again = util::twice(total);\n\tprintln!(\"{total} {café} {again}\");\n}\n";
const UTIL: &str = "/// Doubles a number.\npub fn twice(x: i32) -> i32 {\n    x * 2\n}\n";

fn sh(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new(args[0]).args(&args[1..]).current_dir(dir).output().unwrap().status.success();
    assert!(ok, "{args:?} failed");
}

/// A Cargo project committed once, then edited, and a config folder that
/// opens it with the stand-in agent.
fn fixture() -> (PathBuf, PathBuf) {
    // A folder of its own each time: on Windows the last test's folder can't
    // always be removed while what it started lets go of its files, and a
    // project left in it has nothing new to commit.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!("chat-e2e-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let project = base.join("demo");
    std::fs::create_dir_all(project.join("src")).unwrap();
    // macOS reaches the temporary folder through a symlink; git and the
    // server report the real path, so the test uses it too.
    let project = dunce::canonicalize(&project).unwrap();
    std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    std::fs::write(project.join("src/main.rs"), COMMITTED_MAIN).unwrap();
    std::fs::write(project.join("src/util.rs"), UTIL).unwrap();
    std::fs::write(project.join("notes.go"), "package main\n\nfunc main() {}\n").unwrap();
    sh(&project, &["git", "init", "-q"]);
    // Its own committer, so merges the app makes don't need one set up on the machine.
    sh(&project, &["git", "config", "user.name", "t"]);
    sh(&project, &["git", "config", "user.email", "t@t"]);
    sh(&project, &["git", "add", "."]);
    sh(&project, &["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
    std::fs::write(project.join("src/main.rs"), MAIN).unwrap();

    let config = config_for(&base, &project);
    (project, config)
}

/// These tests share the settings folder's environment variable: one at a time.
static E2E: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Settings that open `project` with the stand-in agent.
fn config_for(base: &Path, project: &Path) -> PathBuf {
    let config = base.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    let settings = serde_json::json!({
        "projects": [project],
        // Python on Windows is `python`; `python3` there is the Store's stand-in.
        "agents": [{ "name": "Mock", "command": if cfg!(windows) { "python" } else { "python3" }, "args": [mock] }],
    });
    std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();
    config
}

/// The app, in a window, reading settings from `config`.
fn boot<'a>(cx: &'a mut TestAppContext, config: &Path) -> Driver<'a> {
    // SAFETY: tests that read settings from disk hold `E2E` while they do.
    unsafe { std::env::set_var("CHAT_CONFIG_DIR", config) };
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx);
        cx.bind_keys(crate::key_bindings());
        super::init_terminal_keys(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::default();
    let made = slot.clone();
    let (_root, vcx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| Workspace::new(window, cx));
        *made.borrow_mut() = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let ws = slot.borrow().clone().unwrap();
    Driver { cx: vcx, ws }
}

struct Driver<'a> {
    cx: &'a mut VisualTestContext,
    ws: Entity<Workspace>,
}

impl Driver<'_> {
    fn read<R>(&mut self, f: impl FnOnce(&Workspace) -> R) -> R {
        let ws = self.ws.clone();
        self.cx.update(|_, cx| f(ws.read(cx)))
    }

    fn act(&mut self, f: impl FnOnce(&mut Workspace, &mut Context<Workspace>)) {
        let ws = self.ws.clone();
        self.cx.update(|_, cx| ws.update(cx, f));
        self.settle();
    }

    /// Let queued work run and draw a fresh frame.
    fn settle(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, _| window.refresh());
        self.cx.run_until_parked();
    }

    /// Wait for a server or a thread to get somewhere.
    fn wait(&mut self, what: &str, secs: u64, mut done: impl FnMut(&mut Self) -> bool) {
        let start = Instant::now();
        loop {
            self.settle();
            if done(self) {
                return;
            }
            assert!(start.elapsed().as_secs() < secs, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn active(&mut self) -> TabKind {
        self.read(|s| s.tabs[s.active].kind.clone())
    }

    /// The middle of character `col` (counted in characters, as shown) of a
    /// pane's row.
    fn point(&mut self, row: usize, col: usize) -> Point<Pixels> {
        // A file shows in its editor: ask it where the character is.
        let ws = self.ws.clone();
        let in_editor = self.cx.update(|_, cx| {
            let s = ws.read(cx);
            let TabKind::File(path) = &s.tabs[s.active].kind else { return None };
            let (edit, Some(Ok(file))) = (s.edits.get(path)?, s.files.get(path)) else { return None };
            let raw = file.text.split('\n').nth(row)?;
            let start: usize = file.text.split('\n').take(row).map(|l| l.len() + 1).sum();
            let shown = file.lines.get(row)?;
            // Character `col` as shown, back to a byte as written.
            let shown_byte = shown.char_indices().nth(col).map_or(shown.len(), |(i, _)| i);
            let span = crate::workspace::syntax::source_span(raw, shown_byte, shown_byte);
            let offset = start + (span.as_ptr() as usize - raw.as_ptr() as usize);
            Some(edit.input.read(cx).range_to_bounds(&(offset..offset)).map(|b| b.origin))
        });
        if let Some(at) = in_editor {
            let at = at.unwrap_or_else(|| panic!("row {row} isn't in view"));
            let (glyph, line) = self.cx.update(|window, _| (super::panes::editor_glyph_width(window), px(crate::theme::editor_line_height())));
            // Left of the middle: a click dead on it goes to whichever side rounding picks.
            return point(at.x + glyph * 0.4, at.y + line / 2.);
        }
        let key: &'static str = Box::leak(format!("code:{row}").into_boxed_str());
        let bounds = self.cx.debug_bounds(key).unwrap_or_else(|| panic!("row {row} isn't drawn"));
        let glyph = self.cx.update(|window, _| super::panes::editor_glyph_width(window));
        point(bounds.left() + glyph * (col as f32 + 0.5), bounds.center().y)
    }

    fn click(&mut self, row: usize, col: usize, modifiers: Modifiers) {
        let at = self.point(row, col);
        self.cx.simulate_mouse_move(at, None, modifiers);
        self.cx.simulate_click(at, modifiers);
        self.settle();
    }

    fn keys(&mut self, keys: &str) {
        // The app's shortcuts are ⌘ on the Mac and Ctrl elsewhere. Tests
        // write them as ⌘ and get the platform's key.
        let keys = if cfg!(target_os = "macos") { keys.to_string() } else { keys.replace("cmd-", "ctrl-") };
        self.cx.simulate_keystrokes(&keys);
        self.settle();
    }

    fn picked(&mut self) -> Option<(String, usize)> {
        self.read(|s| s.symbol.as_ref().map(|m| (m.word.to_string(), m.row)))
    }

    /// The server's ranges for the picked symbol, as the text each covers, by row.
    fn server_marks(&mut self) -> Option<Vec<(usize, String, bool)>> {
        self.read(|s| {
            let mark = s.symbol.as_ref()?;
            let server = mark.server.as_ref()?;
            let mut out = Vec::new();
            for (row, ranges) in &server.rows {
                let line = s.pane_line(&mark.source, *row)?;
                for (r, write) in ranges {
                    out.push((*row, line.get(r.clone()).unwrap_or("<out of range>").to_string(), *write));
                }
            }
            out.sort();
            Some(out)
        })
    }

    /// The row of a diff pane whose text contains `needle` and is of `kind`.
    fn diff_row(&mut self, source: &LineSource, kind: LineKind, needle: &str) -> usize {
        let source = source.clone();
        let needle = needle.to_string();
        self.read(move |s| {
            s.diff_rows(&source).expect("diff loaded").lines.iter().position(|l| l.kind == kind && l.text.contains(&needle)).expect("row in diff")
        })
    }
}

/// The platform's shortcut modifier: ⌘ on the Mac, Ctrl elsewhere.
fn cmd() -> Modifiers {
    if cfg!(target_os = "macos") { Modifiers::command() } else { Modifiers::control() }
}

#[gpui::test]
fn servers_open_in_the_sidebar(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    std::fs::create_dir_all(project.join(".chat")).unwrap();
    std::fs::write(project.join(".chat/servers.json"), r#"{"Web":"read line; echo got:$line; sleep 30"}"#).unwrap();
    let mut d = boot(cx, &config);
    d.act(|s, cx| {
        s.select_project(1, cx);
        s.side_width = px(240.);
        s.open_side(super::Side::Files, cx);
    });
    let active = d.active();
    let tab = d.cx.debug_bounds("side-tab-Servers").expect("Servers tab in the right sidebar");
    d.cx.simulate_click(tab.center(), Modifiers::none());
    d.wait("the server controls", 10, |d| d.cx.debug_bounds("project-server-control-0").is_some());
    let click = |d: &mut Driver, name: &'static str| {
        let bounds = d.cx.debug_bounds(name).unwrap_or_else(|| panic!("missing {name}"));
        let sidebar = d.cx.debug_bounds("right-sidebar").unwrap();
        assert!(bounds.left() >= sidebar.left() && bounds.right() <= sidebar.right(), "{name} fits in the sidebar");
        d.cx.simulate_click(bounds.center(), Modifiers::none());
        d.settle();
    };
    let expanded_height = d.cx.debug_bounds("server-group-demo").unwrap().size.height;
    click(&mut d, "server-folder-demo");
    assert!(d.cx.debug_bounds("server-group-demo").unwrap().size.height < expanded_height);
    click(&mut d, "server-folder-demo");
    click(&mut d, "project-server-control-0");
    d.wait("the active command", 5, |d| d.cx.debug_bounds("server-running-0").is_some());
    click(&mut d, "server-logs-0");
    assert!(d.cx.debug_bounds("project-server-output").is_some());
    // The log opens in a window of its own, with room to read it, and Escape closes it.
    click(&mut d, "expand-server-output");
    let sidebar = d.cx.debug_bounds("right-sidebar").unwrap();
    let log = d.cx.debug_bounds("server-log-window").expect("the log in a window over the app");
    assert!(log.size.width > sidebar.size.width * 2. && log.left() < sidebar.left(), "the window is wider than the sidebar");
    assert!(d.read(|s| s.run_log.is_open()));
    // Keys typed over the window go to the server, as at its terminal.
    assert!(d.cx.debug_bounds("server-log-typing").is_some(), "the window says typing reaches the server");
    d.keys("h i enter");
    d.wait("the server to read the typed line", 5, |d| d.read(|s| s.run_log_text().is_some_and(|t| t.contains("got:hi"))));
    d.keys("escape");
    assert!(d.read(|s| !s.run_log.is_open()));
    // (The harness keeps a drawn element's bounds after it's gone: the state is what says it went.)
    d.wait("the log's window to fade out", 3, |d| d.read(|s| !s.run_log.covers()));
    // The fade ends by the clock, between frames: draw one without the window before clicking under it.
    d.settle();
    click(&mut d, "project-server-control-0");
    d.wait("the stopped command", 5, |d| d.cx.debug_bounds("server-stopped-0").is_some());
    assert_eq!(d.active(), active);
    assert!(d.read(|s| s.side_open && s.side == super::Side::Servers));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A swipe over an open log moves the log or the panel, never both: gpui
/// alone would scroll every list under the pointer.
#[gpui::test]
fn a_server_log_scrolls_apart_from_its_panel(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    std::fs::create_dir_all(project.join(".chat")).unwrap();
    // Enough output to scroll the log, and enough commands to scroll the panel.
    let mut commands = serde_json::Map::new();
    commands.insert("Web".into(), "seq 1 300; sleep 30".into());
    for n in 0..60 {
        commands.insert(format!("z{n:02}"), "sleep 30".into());
    }
    std::fs::write(project.join(".chat/servers.json"), serde_json::Value::Object(commands).to_string()).unwrap();
    let mut d = boot(cx, &config);
    d.act(|s, cx| {
        s.select_project(1, cx);
        s.side_width = px(240.);
        s.open_side(super::Side::Servers, cx);
    });
    d.wait("the server controls", 10, |d| d.cx.debug_bounds("project-server-control-0").is_some());
    let click = |d: &mut Driver, name: &'static str| {
        let at = d.cx.debug_bounds(name).unwrap_or_else(|| panic!("missing {name}")).center();
        d.cx.simulate_click(at, Modifiers::none());
        d.settle();
    };
    click(&mut d, "project-server-control-0");
    d.wait("the active command", 5, |d| d.cx.debug_bounds("server-running-0").is_some());
    click(&mut d, "server-logs-0");
    d.wait("a log long enough to scroll", 5, |d| d.cx.debug_bounds("project-server-output").is_some_and(|b| b.size.height > px(200.)));
    let wheel = |d: &mut Driver, name: &'static str, by: f32| {
        // Each a swipe of its own.
        std::thread::sleep(Duration::from_millis(200));
        let at = d.cx.debug_bounds(name).unwrap_or_else(|| panic!("missing {name}")).center();
        d.cx.simulate_event(gpui::ScrollWheelEvent { position: at, delta: gpui::ScrollDelta::Pixels(point(px(0.), px(by))), ..Default::default() });
        d.settle();
        d.read(|s| s.side_scroll.offset().y)
    };
    assert!(d.read(|s| s.side_scroll.max_offset().y) > px(150.), "the panel has room to scroll");
    // Away from the log, the panel scrolls as ever.
    assert_eq!(wheel(&mut d, "server-folder-demo", -40.), px(-40.));
    // Up over the log, which follows its end: the log moves, the panel stays.
    assert_eq!(wheel(&mut d, "project-server-output", 60.), px(-40.));
    // Back down over the log: its own again, while it has somewhere to go.
    assert_eq!(wheel(&mut d, "project-server-output", -1e6), px(-40.));
    // At its end, a swipe down over it is the panel's.
    assert_eq!(wheel(&mut d, "project-server-output", -50.), px(-90.));
    // Back to the top, where the command's control is in sight to stop it.
    d.act(|s, _| s.side_scroll.set_offset(point(px(0.), px(0.))));
    click(&mut d, "project-server-control-0");
    d.wait("the stopped command", 5, |d| d.cx.debug_bounds("server-stopped-0").is_some());
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn drives_code_review_with_rust_analyzer(cx: &mut TestAppContext) {
    let env = crate::agent::shell_path();
    let Some(ra) = crate::lsp::which("rust-analyzer", env.as_deref()).filter(|p| !crate::lsp::proxy_missing(p)) else {
        eprintln!("rust-analyzer isn't installed; skipping");
        return;
    };
    eprintln!("using {}", ra.display());
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let main_rs = project.join("src/main.rs");
    let util_rs = project.join("src/util.rs");
    let main_src = LineSource::File(main_rs.clone());

    // ── Opening a file starts the server; the header follows it. ──────────────
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    let first = d.read(|s| s.lsp_badge(&main_rs).map(|b| b.text.to_string()));
    eprintln!("badge on open: {first:?}");
    assert!(first.as_deref().is_some_and(|b| b.starts_with("rust-analyzer")), "{first:?}");
    let mut seen = Vec::new();
    d.wait("rust-analyzer to be ready", 240, |d| {
        let badge = d.read(|s| s.lsp_badge(&main_rs).map(|b| (b.text.to_string(), b.warn)));
        if let Some((text, warn)) = &badge {
            assert!(!warn, "server trouble: {text}");
            if seen.last() != Some(text) {
                seen.push(text.clone());
            }
        }
        badge.is_some_and(|(t, _)| t == "rust-analyzer")
    });
    eprintln!("badge went through: {seen:?}");

    // ── Plain click picks a word; the text match shows at once. ───────────────
    // Row 3 is `\tlet total = util::twice(21);`, shown as four spaces.
    d.click(3, 8, Modifiers::none());
    assert_eq!(d.picked(), Some(("total".into(), 3)));
    // A click on a space lets it go.
    d.click(3, 2, Modifiers::none());
    assert_eq!(d.picked(), None);

    // The server's highlights replace the text match, once indexing allows.
    let mut marks = None;
    d.wait("highlights for `total`", 120, |d| {
        if d.picked().is_none() {
            d.click(3, 8, Modifiers::none());
        }
        marks = d.server_marks();
        if marks.is_none() {
            // Indexing may still be under way; pick again later.
            std::thread::sleep(Duration::from_millis(300));
            d.act(|s, _| s.symbol = None);
        }
        marks.is_some()
    });
    let marks = marks.unwrap();
    eprintln!("`total` highlights: {marks:?}");
    assert!(marks.iter().all(|(_, text, _)| text == "total"), "{marks:?}");
    let rows: Vec<usize> = marks.iter().map(|m| m.0).collect();
    for row in [3, 4, 5, 6] {
        assert!(rows.contains(&row), "no highlight on row {row}: {marks:?}");
    }

    // Tabs before it, two bytes in `é`: the ranges still land on `café`.
    d.click(4, 8, Modifiers::none());
    assert_eq!(d.picked(), Some(("café".into(), 4)));
    d.wait("highlights for `café`", 30, |d| d.server_marks().is_some());
    let marks = d.server_marks().unwrap();
    eprintln!("`café` highlights: {marks:?}");
    assert!(marks.iter().all(|(_, text, _)| text == "café"), "{marks:?}");
    assert!(marks.iter().any(|m| m.0 == 4) && marks.iter().any(|m| m.0 == 6), "{marks:?}");

    // Escape lets the pick go.
    d.keys("escape");
    assert_eq!(d.picked(), None);

    // ── ⌘ over a word makes it a link; letting go takes it away. ─────────────
    let twice = d.point(3, 22);
    d.cx.simulate_mouse_move(twice, None, cmd());
    d.settle();
    let link = d.read(|s| s.servers.link.clone());
    assert!(link.as_ref().is_some_and(|l| l.source == main_src && l.row == 3 && l.range == (22..27)), "link: {:?}", link.map(|l| l.range));
    d.cx.simulate_modifiers_change(Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.servers.link.is_none()));
    // Pressing ⌘ while resting on a word links it without moving.
    d.cx.simulate_mouse_move(twice, None, Modifiers::none());
    d.settle();
    d.cx.simulate_modifiers_change(cmd());
    d.settle();
    assert!(d.read(|s| s.servers.link.is_some()), "⌘ pressed in place didn't link");
    d.cx.simulate_modifiers_change(Modifiers::none());
    d.settle();

    // ── ⌘-click goes to the definition, in another file. ─────────────────────
    d.click(3, 22, cmd());
    d.wait("the jump to util.rs", 30, |d| d.active() == TabKind::File(util_rs.clone()));
    assert_eq!(d.picked(), Some(("twice".into(), 1)), "the symbol landed on is picked");
    assert_eq!(d.read(|s| s.servers.back.len()), 1);

    // ── Back and forward. ────────────────────────────────────────────────────
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(main_rs.clone()), "⌃- goes back");
    d.keys("ctrl-shift--");
    assert_eq!(d.active(), TabKind::File(util_rs.clone()), "⌃⇧- goes forward");
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(main_rs.clone()));

    // ── A library's source: a long path outside the project. ────────────────
    // In a narrow window its header path gives way to the labels beside it.
    d.cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    d.settle();
    // `\tprintln!(…)` on row 6: `println` at character 4.
    d.click(6, 4, cmd());
    d.wait("a jump into the standard library", 60, |d| matches!(d.active(), TabKind::File(p) if !p.starts_with(&project)));
    let shown = d.read(|s| match &s.tabs[s.active].kind {
        TabKind::File(p) => s.relative(p),
        _ => String::new(),
    });
    eprintln!("library header: {shown}");
    assert!(shown.starts_with("~/") || !shown.starts_with("/Users/"), "shown from home: {shown}");
    let (path, trailing) = (d.cx.debug_bounds("pane-path").unwrap(), d.cx.debug_bounds("pane-trailing").unwrap());
    eprintln!("path {path:?} / labels {trailing:?}");
    assert!(path.right() <= trailing.left(), "the path runs under the labels");
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(main_rs.clone()));
    d.cx.simulate_resize(gpui::size(px(1600.), px(1000.)));
    d.settle();

    // ── F12 on the picked symbol. ────────────────────────────────────────────
    d.click(5, 22, Modifiers::none());
    assert_eq!(d.picked(), Some(("twice".into(), 5)));
    d.keys("f12");
    d.wait("F12 to util.rs", 30, |d| d.active() == TabKind::File(util_rs.clone()));

    // ── Hover shows the doc comment. ─────────────────────────────────────────
    // util.rs row 1: `pub fn twice(x: i32) -> i32 {`
    let at = d.point(1, 8);
    d.cx.simulate_mouse_move(at, None, Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.servers.hover.is_some()), "resting on a word starts a hover");
    d.cx.executor().advance_clock(lsp::HOVER_DELAY + Duration::from_millis(50));
    d.wait("the hover card", 30, |d| d.read(|s| s.servers.hover.as_ref().is_some_and(|h| h.text.is_some())));
    let text = d.read(|s| s.servers.hover.as_ref().and_then(|h| h.text.clone())).unwrap();
    eprintln!("hover: {text:?}");
    assert!(text.contains("Doubles a number") && text.contains("fn twice"), "{text}");
    // The pointer can go into the card, and it stays while it's there.
    let card = d.cx.debug_bounds("lsp-hover").expect("the card is drawn");
    d.cx.simulate_mouse_move(card.center(), None, Modifiers::none());
    d.settle();
    d.cx.executor().advance_clock(lsp::CARD_GRACE * 2);
    d.settle();
    assert!(d.read(|s| s.servers.in_card && s.servers.hover.is_some()), "the card stays with the pointer in it");
    // Moving off it, onto the space after `pub`, takes it away after a moment.
    let off = d.point(1, 3);
    d.cx.simulate_mouse_move(off, None, Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.servers.hover.is_some()), "the card waits for the pointer to come back");
    d.cx.executor().advance_clock(lsp::CARD_GRACE + Duration::from_millis(50));
    d.settle();
    assert!(d.read(|s| s.servers.hover.is_none()));

    // ── ⌘⇧-click lists references; Escape closes the list. ──────────────────
    d.click(1, 8, Modifiers { shift: true, ..cmd() });
    d.wait("the references list", 30, |d| d.read(|s| s.popup.is_some()));
    d.keys("escape");
    assert!(d.read(|s| s.popup.is_none()), "Escape closes the list");
    // Each entry, picked by keyboard, goes to a use of `twice` and can be
    // gone back from. The order is the server's.
    let mut landed = Vec::new();
    for k in 1..=3 {
        d.act(|s, cx| s.open(TabKind::File(util_rs.clone()), cx));
        d.click(1, 8, Modifiers { shift: true, ..cmd() });
        d.wait("the references list again", 30, |d| d.read(|s| s.popup.is_some()));
        d.act(|s, _| s.servers.at = None);
        d.keys(&format!("{}enter", "down ".repeat(k)));
        assert!(d.read(|s| s.popup.is_none()), "Enter picks and closes");
        d.wait("a jump from the list", 30, |d| d.read(|s| s.servers.at.is_some()));
        let tab = d.active();
        let (word, row) = d.picked().expect("the reference is picked");
        let src = match &tab {
            TabKind::File(p) => LineSource::File(p.clone()),
            other => panic!("landed on {other:?}"),
        };
        let line = d.read(|s| s.pane_line(&src, row)).unwrap();
        assert_eq!(word, "twice");
        assert!(line.contains("twice"), "{line}");
        landed.push((tab, row));
    }
    eprintln!("references landed on: {landed:?}");
    let mut places = landed.clone();
    places.sort_by_key(|(t, r)| (format!("{t:?}"), *r));
    places.dedup();
    assert_eq!(places.len(), 3, "three different places: {landed:?}");
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(util_rs.clone()), "back from a reference");

    // ── A Git diff: added lines go through the server, removed lines by name. ─
    d.act(|s, cx| s.open(TabKind::GitDiff(main_rs.clone(), false), cx));
    let diff = LineSource::GitDiff(main_rs.clone(), false);
    d.wait("the Git diff", 30, |d| d.read(|s| s.diff_sides(&diff).is_some()));
    let added = d.diff_row(&diff, LineKind::Add, "again");
    let removed = d.diff_row(&diff, LineKind::Del, "unused");
    // `\tlet again = util::twice(total);`: `twice` at 22, `total` at 28.
    d.click(added, 28, Modifiers::none());
    assert_eq!(d.picked(), Some(("total".into(), added)));
    d.wait("highlights in the diff", 30, |d| d.server_marks().is_some());
    let marks = d.server_marks().unwrap();
    eprintln!("diff highlights: {marks:?}");
    assert!(marks.iter().all(|(_, text, _)| text == "total"), "{marks:?}");
    assert!(marks.iter().any(|m| m.0 == added), "{marks:?}");
    let unmapped = d.read(|s| s.symbol.as_ref().and_then(|m| m.server.as_ref()).is_some_and(|m| m.unmapped.contains(&removed)));
    assert!(unmapped, "the removed row falls back to the text match");

    d.click(added, 22, cmd());
    d.wait("a jump from the diff's added line", 30, |d| d.active() == TabKind::File(util_rs.clone()));
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::GitDiff(main_rs.clone(), false), "back to the diff");
    // `\tlet unused = util::twice(1);` is gone from the file: found by name.
    // (`twice` is at 23 here: `unused` is a character longer than `total`.)
    d.click(removed, 23, cmd());
    d.wait("a jump from the diff's removed line", 30, |d| d.active() == TabKind::File(util_rs.clone()));
    assert_eq!(d.picked().map(|p| p.0), Some("twice".into()));

    // ── An edit on disk reaches the pane and the server. ─────────────────────
    std::fs::write(&util_rs, format!("// moved down a line\n{UTIL}")).unwrap();
    d.act(|s, cx| s.refresh_git(cx));
    let (shown, sent) = d.read(|s| {
        let shown = match s.files.get(&util_rs) {
            Some(Ok(f)) => f.lines.first().map(|l| l.to_string()),
            _ => None,
        };
        let sent = s.servers.all.values().find_map(|srv| srv.text(&util_rs).map(str::to_string));
        (shown, sent)
    });
    assert_eq!(shown.as_deref(), Some("// moved down a line"));
    assert!(sent.is_some_and(|t| t.starts_with("// moved down a line")));
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    d.click(3, 22, cmd());
    d.wait("a jump to the moved definition", 30, |d| d.active() == TabKind::File(util_rs.clone()) && d.picked() == Some(("twice".into(), 2)));

    // ── The bolt in the status bar: logs, memory, restart and stop. ─────────
    let ra = |s: &Workspace| s.servers.all.iter().find(|(_, srv)| srv.spec.name == "rust-analyzer").map(|(id, srv)| (*id, srv.status.clone()));
    let open_menu = |d: &mut Driver| {
        // A click on a trigger just after its menu closed counts as closing it;
        // a person's next click comes later than that.
        std::thread::sleep(Duration::from_millis(450));
        let bolt = d.cx.debug_bounds("servers-button").expect("the bolt shows once a server runs");
        d.cx.simulate_click(bolt.center(), Modifiers::none());
        d.settle();
        assert_eq!(d.read(|s| s.popup_anchor), Some(super::servers::SERVERS), "the bolt opens the servers menu");
    };
    // Memory is read as soon as the server runs.
    d.wait("a memory reading", 30, |d| d.read(|s| s.servers.all.values().any(|srv| srv.memory.is_some_and(|m| m > 1024 * 1024))));
    let ws = d.ws.clone();
    let line = d.cx.update(|_, cx| {
        let colors = crate::theme::palette(cx);
        ws.read(cx).servers.all.values().find(|srv| srv.spec.name == "rust-analyzer").map(|srv| super::servers::status_line(srv, colors).text)
    });
    eprintln!("status line: {line:?}");
    assert!(line.as_deref().is_some_and(|l| l.starts_with("Running — ") && l.ends_with(" MB")), "{line:?}");

    // Down to rust-analyzer, → into its submenu, Enter on View Logs.
    open_menu(&mut d);
    d.keys("down right enter");
    assert!(d.read(|s| s.popup.is_none()), "picking in the submenu closes the menu");
    assert_eq!(d.active(), TabKind::ServerLog("rust-analyzer".into(), project.clone()));
    let logged = d.read(|s| s.servers.logs.get(&("rust-analyzer".to_string(), project.clone())).map(|l| l.iter().map(|x| x.to_string()).collect::<Vec<_>>()).unwrap_or_default());
    assert!(logged.iter().any(|l| l.contains("started ")), "the start is logged");
    assert!(logged.iter().any(|l| l.contains("→ initialize #")), "requests are logged");
    assert!(logged.iter().any(|l| l.contains("← reply #")), "replies are logged");
    // It opens at the newest line.
    let last: &'static str = Box::leak(format!("log-line:{}", logged.len() - 1).into_boxed_str());
    assert!(d.cx.debug_bounds(last).is_some(), "the log tab opens at its last line");

    // ← backs out of a submenu without closing the menu; Escape then closes it.
    open_menu(&mut d);
    d.keys("down right left");
    assert!(d.read(|s| s.popup.is_some()), "← leaves the menu open");
    d.keys("escape");
    assert!(d.read(|s| s.popup.is_none()));

    // Restart Server: a fresh process, with the files the old one had.
    let (before, _) = d.read(ra).unwrap();
    open_menu(&mut d);
    d.keys("down right down enter");
    let (after, _) = d.read(ra).unwrap();
    assert_ne!(before, after, "restarted as a new server");
    assert!(d.read(|s| s.servers.all[&after].has(&main_rs)), "it has the open files");
    d.wait("the restarted server", 240, |d| d.read(|s| s.lsp_badge(&main_rs).is_some_and(|b| b.text == "rust-analyzer")));
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    d.click(3, 22, cmd());
    d.wait("a jump with the restarted server", 30, |d| d.active() == TabKind::File(util_rs.clone()));

    // Stop Server: it stays stopped, and says so, even as files open.
    open_menu(&mut d);
    d.keys("down right down down enter");
    assert_eq!(d.read(ra).map(|r| r.1), Some(crate::lsp::Status::Stopped));
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    assert_eq!(d.read(ra).map(|r| r.1), Some(crate::lsp::Status::Stopped), "opening a file doesn't start it again");
    assert_eq!(d.read(|s| s.servers.all.len()), 1);
    assert_eq!(d.read(|s| s.lsp_badge(&main_rs).map(|b| b.text.to_string())).as_deref(), Some("rust-analyzer stopped"));
    d.click(3, 22, cmd());
    assert_eq!(d.read(|s| s.servers.notice.as_ref().map(|n| n.0.to_string())).as_deref(), Some("rust-analyzer stopped"));

    // Restart All Servers, the last item that can be picked while all are stopped.
    open_menu(&mut d);
    d.keys("up enter");
    d.wait("everything restarted", 240, |d| d.read(|s| s.lsp_badge(&main_rs).is_some_and(|b| b.text == "rust-analyzer")));
    // Memory keeps being read while it runs: once loaded, it's well past what it started at.
    d.cx.executor().advance_clock(Duration::from_secs(3));
    d.wait("a later memory reading", 30, |d| d.read(|s| s.servers.all.values().any(|srv| srv.memory.is_some_and(|m| m > 20 * 1024 * 1024))));
    eprintln!("memory once loaded: {:?}", d.read(|s| s.servers.all.values().filter_map(|srv| srv.memory).map(super::servers::bytes).collect::<Vec<_>>()));

    // ── No server installed: the header says so, and so does ⌘-click. ───────
    let go = project.join("notes.go");
    d.act(|s, cx| s.open(TabKind::File(go.clone()), cx));
    let badge = d.read(|s| s.lsp_badge(&go).map(|b| (b.text.to_string(), b.warn, b.tooltip.map(|t| t.to_string()))));
    eprintln!("go badge: {badge:?}");
    if crate::lsp::which("gopls", env.as_deref()).is_none() {
        let (text, warn, tip) = badge.expect("a badge for Go");
        assert!(warn && text == "gopls not found", "{text}");
        assert!(tip.is_some_and(|t| t.contains("go install")));
        d.click(2, 6, cmd());
        let notice = d.read(|s| s.servers.notice.as_ref().map(|n| n.0.to_string()));
        assert_eq!(notice.as_deref(), Some("gopls not found"));
    }

    // ── Closing every tab lets the server go after a while. ─────────────────
    d.act(|s, cx| {
        while s.tabs.len() > 1 {
            let last = s.tabs.len() - 1;
            s.close(last, cx);
        }
    });
    assert!(d.read(|s| s.servers.all.values().all(|srv| srv.documents().next().is_none())));
    d.cx.executor().advance_clock(lsp::IDLE + Duration::from_secs(1));
    d.settle();
    assert!(d.read(|s| s.servers.all.is_empty()), "idle servers are stopped");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// TypeScript and JSON, installed on first use into a fresh settings folder,
/// then driven like the Rust test. Fetches from npm, so it runs on request:
/// `cargo test installs_and_drives -- --ignored --nocapture`.
#[gpui::test]
#[ignore = "installs language servers from npm"]
fn installs_and_drives_typescript_and_json(cx: &mut TestAppContext) {
    let env = crate::agent::shell_path();
    if crate::lsp::which("npm", env.as_deref()).is_none() {
        eprintln!("npm isn't installed; skipping");
        return;
    }
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let base = std::env::temp_dir().join(format!("chat-e2e-ts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let project = base.join("web");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let project = dunce::canonicalize(&project).unwrap();
    let files = [
        ("package.json", "{\n  \"name\": \"web\",\n  \"version\": \"1.0.0\",\n  \"private\": true\n}\n"),
        ("tsconfig.json", "{\n  \"compilerOptions\": { \"strict\": true, \"target\": \"es2020\", \"module\": \"esnext\", \"moduleResolution\": \"bundler\" },\n  \"include\": [\"src\"]\n}\n"),
        ("src/util.ts", "/** Doubles a number. */\nexport function twice(x: number): number {\n\treturn x * 2;\n}\n"),
        ("src/main.ts", "import { twice } from \"./util\";\n\nconst café = twice(21);\nconsole.log(café, twice(café));\n"),
        ("styles.css", ":root { --accent: red; }\nbody { color: var(--accent); }\n"),
    ];
    for (name, text) in files {
        std::fs::write(project.join(name), text).unwrap();
    }
    let config = config_for(&base, &project);
    let mut d = boot(cx, &config);
    let main_ts = project.join("src/main.ts");
    let util_ts = project.join("src/util.ts");
    let badge = |d: &mut Driver, path: &Path| d.read(|s| s.lsp_badge(path).map(|b| b.text.to_string()));

    // ── First use installs it; the header says so, then it runs. ─────────────
    d.act(|s, cx| s.open(TabKind::File(main_ts.clone()), cx));
    let first = badge(&mut d, &main_ts);
    eprintln!("badge on open: {first:?}");
    let on_path = crate::lsp::which("typescript-language-server", env.as_deref()).is_some();
    eprintln!("typescript-language-server on PATH: {on_path}");
    // The project has no TypeScript of its own, so Chat installs one either way.
    assert_eq!(first.as_deref(), Some("typescript-language-server installing…"));
    let started = Instant::now();
    let mut seen = Vec::new();
    d.wait("typescript-language-server to install and start", 300, |d| {
        let b = badge(d, &main_ts);
        if let Some(b) = &b {
            assert!(!b.ends_with("crashed") && !b.ends_with("not found"), "{b}: {:?}", d.read(|s| s.servers.logs.values().flatten().map(|l| l.to_string()).collect::<Vec<_>>()));
            if seen.last() != Some(b) {
                seen.push(b.clone());
            }
        }
        b.as_deref() == Some("typescript-language-server")
    });
    eprintln!("badge went through {seen:?} in {:.1}s", started.elapsed().as_secs_f32());
    let bin = config.join("servers/typescript-language-server/node_modules/.bin/typescript-language-server");
    assert!(bin.exists(), "installed under Chat's settings folder");
    let key = ("typescript-language-server".to_string(), project.clone());
    let log = d.read(|s| s.servers.logs.get(&key).map(|l| l.iter().map(|x| x.to_string()).collect::<Vec<_>>()).unwrap_or_default());
    assert!(log.iter().any(|l| l.contains("installed ")), "the install is logged");

    // ── ⌘-click across files: tsserver may still be loading the project. ────
    // `const café = twice(21);`: `twice` at character 13.
    let start = Instant::now();
    loop {
        d.click(2, 13, cmd());
        let jumped = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            d.settle();
            d.active() == TabKind::File(util_ts.clone())
        });
        if jumped {
            break;
        }
        assert!(start.elapsed().as_secs() < 90, "no jump to util.ts: {:?}", d.read(|s| s.servers.notice.as_ref().map(|n| n.0.to_string())));
    }
    assert_eq!(d.picked(), Some(("twice".into(), 1)), "lands on the definition");
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(main_ts.clone()));

    // ── Highlights count in UTF-16 here: `é` must still land on `café`. ──────
    d.click(2, 6, Modifiers::none());
    assert_eq!(d.picked(), Some(("café".into(), 2)));
    d.wait("highlights for `café`", 60, |d| d.server_marks().is_some());
    let marks = d.server_marks().unwrap();
    eprintln!("`café` highlights: {marks:?}");
    assert!(marks.iter().all(|(_, text, _)| text == "café"), "{marks:?}");
    let rows: Vec<usize> = marks.iter().map(|m| m.0).collect();
    assert!(rows.contains(&2) && rows.contains(&3), "{marks:?}");
    // After `café` on row 3, `twice(café)` still lines up.
    assert_eq!(marks.iter().filter(|m| m.0 == 3).count(), 2, "{marks:?}");

    // ── Hover: the doc comment and the signature. ───────────────────────────
    d.act(|s, cx| s.open(TabKind::File(util_ts.clone()), cx));
    let at = d.point(1, 17);
    d.cx.simulate_mouse_move(at, None, Modifiers::none());
    d.settle();
    d.cx.executor().advance_clock(lsp::HOVER_DELAY + Duration::from_millis(50));
    d.wait("the hover card", 30, |d| d.read(|s| s.servers.hover.as_ref().is_some_and(|h| h.text.is_some())));
    let text = d.read(|s| s.servers.hover.as_ref().and_then(|h| h.text.clone())).unwrap();
    eprintln!("hover: {text:?}");
    assert!(text.contains("Doubles a number") && text.contains("function twice"), "{text}");
    let parts = super::lsp::hover_parts(&text);
    assert!(matches!(parts.first(), Some(super::lsp::HoverPart::Code { lang, .. }) if lang == "typescript"), "{parts:?}");

    // ── JSON installs its package; CSS shares it and starts at once. ─────────
    let package = project.join("package.json");
    d.act(|s, cx| s.open(TabKind::File(package.clone()), cx));
    assert_eq!(badge(&mut d, &package).as_deref(), Some("vscode-json-language-server installing…"));
    d.wait("the JSON server", 300, |d| badge(d, &package).as_deref() == Some("vscode-json-language-server"));
    let css = project.join("styles.css");
    d.act(|s, cx| s.open(TabKind::File(css.clone()), cx));
    d.wait("the CSS server", 60, |d| badge(d, &css).as_deref() == Some("vscode-css-language-server"));
    let css_log = d.read(|s| s.servers.logs.get(&("vscode-css-language-server".to_string(), project.clone())).map(|l| l.iter().map(|x| x.to_string()).collect::<Vec<_>>()).unwrap_or_default());
    eprintln!("css log: {:?}", css_log.iter().take(4).collect::<Vec<_>>());
    assert!(!css_log.iter().any(|l| l.contains("installing vscode-css-language-server into")), "CSS reuses the JSON install");
    // ⌘-click a CSS variable to where it's declared.
    // `body { color: var(--accent); }`: `accent` at character 22.
    let start = Instant::now();
    loop {
        d.click(1, 22, cmd());
        let landed = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            d.settle();
            d.picked().is_some_and(|(_, row)| row == 0)
        });
        if landed {
            break;
        }
        assert!(start.elapsed().as_secs() < 30, "no jump to the declaration: {:?}", d.read(|s| s.servers.notice.as_ref().map(|n| n.0.to_string())));
    }

    // Chat's own install can be updated from the menu.
    let managed = d.read(|s| s.servers.all.values().filter(|srv| crate::lsp::install::managed(&srv.spec, env.as_deref())).map(|srv| srv.spec.name.clone()).collect::<Vec<_>>());
    eprintln!("managed by Chat: {managed:?}");
    assert!(managed.contains(&"typescript-language-server".to_string()));
    let _ = std::fs::remove_dir_all(&base);
}

/// The terminal's scrollbar, through its real mouse handlers: dragging the
/// thumb, pressing the track, and the wheel bringing it back.
#[gpui::test]
fn scrolls_the_terminal_with_its_bar(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let cwd = project.clone();
    d.act(move |s, cx| s.open(TabKind::Terminal(cwd), cx));
    let term = d.read(|s| match s.terminals.values().next() {
        Some(Ok(t)) => t.clone(),
        _ => panic!("no terminal"),
    });
    let state = |d: &mut Driver| d.cx.update(|_, cx| term.read(cx).scroll_state());
    // Enough output to scroll back through.
    d.cx.update(|_, cx| term.update(cx, |t, cx| t.type_text(if cfg!(windows) { "1..500\r" } else { "seq 1 500\n" }, cx)));
    d.wait("output with history", 30, |d| state(d).1 > 300);
    let (offset, history) = state(&mut d);
    assert_eq!(offset, 0, "it follows the output");
    let bar = d.cx.debug_bounds("terminal-bar").expect("a bar once there's history");
    eprintln!("bar {bar:?}, history {history}");

    // The thumb starts at the bottom; drag it to the top.
    let low = point(bar.center().x, bar.bottom() - px(4.));
    d.cx.simulate_mouse_move(low, None, Modifiers::none());
    d.cx.simulate_mouse_down(low, gpui::MouseButton::Left, Modifiers::none());
    let high = point(bar.center().x, bar.top() - px(200.));
    d.cx.simulate_mouse_move(high, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(high, gpui::MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(state(&mut d).0, history, "dragged to the top of the history");

    // Pressing the track's middle goes about halfway.
    d.cx.simulate_click(bar.center(), Modifiers::none());
    d.settle();
    let middle = state(&mut d).0 as f32 / history as f32;
    assert!((0.35..0.65).contains(&middle), "pressing the middle went to {middle}");

    // Presses on the bar aren't the start of a selection in the terminal.
    assert!(!d.cx.update(|_, cx| term.read(cx).has_selection()), "a press on the bar selected text");
    // The wheel still scrolls, down to the bottom.
    d.cx.simulate_event(gpui::ScrollEvent {
        position: point(bar.left() - px(100.), bar.center().y),
        delta: gpui::ScrollDelta::Lines(point(0., -10_000.)),
        ..Default::default()
    });
    d.settle();
    assert_eq!(state(&mut d).0, 0, "the wheel goes back to the bottom");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ F over a terminal finds in its output, not in the thread; ↵ steps
/// through the matches and esc puts focus back in the shell.
#[gpui::test]
fn finds_in_the_terminal(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let cwd = project.clone();
    d.act(move |s, cx| s.open(TabKind::Terminal(cwd), cx));
    let term = d.read(|s| match s.terminals.values().next() {
        Some(Ok(t)) => t.clone(),
        _ => panic!("no terminal"),
    });
    d.cx.update(|_, cx| term.update(cx, |t, cx| t.type_text(if cfg!(windows) { "'needle','hay','needle'\r" } else { "printf 'needle\\nhay\\nneedle\\n'\n" }, cx)));
    d.settle();
    // Off the Mac Ctrl F belongs to the shell; the terminal finds on Ctrl Shift F.
    d.keys(if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-shift-f" });
    d.settle();
    assert!(!d.read(|s| s.thread_find_open), "⌘ F in the terminal opened the thread's find");
    assert!(d.cx.update(|_, cx| term.read(cx).find_state().is_some()), "the terminal's find didn't open");
    d.keys("n e e d l e");
    // The command line echoes it too: wait for the output's two.
    d.wait("matches", 30, |d| d.cx.update(|_, cx| term.read(cx).find_state().is_some_and(|(_, n)| n >= 3)));
    let at = d.cx.update(|_, cx| term.read(cx).find_state()).unwrap().0;
    d.keys("enter");
    d.settle();
    assert_ne!(d.cx.update(|_, cx| term.read(cx).find_state()).unwrap().0, at, "↵ stepped to another match");
    d.keys("escape");
    d.settle();
    assert!(d.cx.update(|_, cx| term.read(cx).find_state().is_none()), "esc closed it");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Each folder of a project gets its own terminal tab, and closing one leaves
/// the other's shell running.
#[gpui::test]
fn keeps_a_terminal_per_folder(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let other = project.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut d = boot(cx, &config);
    let (a, b) = (project.clone(), other.clone());
    d.act(move |s, cx| {
        s.open(TabKind::Terminal(a.clone()), cx);
        s.open(TabKind::Terminal(b), cx);
        // Asking for the first folder again goes back to its tab.
        s.open(TabKind::Terminal(a), cx);
    });
    let terminals = |s: &Workspace| s.tabs.iter().filter(|t| matches!(t.kind, TabKind::Terminal(_))).count();
    assert_eq!(d.read(terminals), 2);
    assert_eq!(d.read(|s| s.terminals.len()), 2);
    let shown = project.clone();
    assert!(d.read(move |s| s.tabs[s.active].kind == TabKind::Terminal(shown)));
    d.act(|s, cx| s.close(s.active, cx));
    assert_eq!(d.read(terminals), 1);
    let kept = other.clone();
    assert!(d.read(move |s| s.terminals.contains_key(&kept) && s.terminals.len() == 1));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Open with: the file header's button lists the editors, with their icons
/// and Reveal in Finder; a right-click in the Files page offers them in a
/// submenu, leaving out those that don't open folders when it's a folder.
#[gpui::test]
fn offers_other_editors(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    // Stand-ins for whatever this Mac has installed, put in once the real
    // lookup at startup is done.
    let fake = |name: &str, icon: bool, folders: bool| crate::editors::Editor {
        name: name.into(),
        app: PathBuf::from(format!("/nonexistent/{name}.app")),
        icon: icon.then(|| PathBuf::from("/nonexistent/icon.png")),
        folders,
    };
    let editors = crate::editors::Editors { list: vec![fake("Coder", true, true), fake("Jotter", false, false)], finder: None };
    let file = project.join("src/main.rs");
    let opened = file.clone();
    d.act(move |s, cx| {
        s.editors = Rc::new(editors);
        s.side = super::Side::Files;
        s.open(TabKind::File(opened), cx);
    });
    let labels = |d: &mut Driver| {
        let ws = d.ws.clone();
        d.cx.update(|_, cx| ws.read(cx).popup.clone().map(|m| m.read(cx).labels(cx)))
    };

    // The header's button, right above the file.
    let button = d.cx.debug_bounds(super::panes::OPEN_WITH).expect("an Open with button in the file's header");
    d.cx.simulate_click(button.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.popup_anchor), Some(super::panes::OPEN_WITH));
    let (items, _) = labels(&mut d).expect("a list of editors");
    assert_eq!(items, ["Coder [img]", "Jotter", chat_core::platform::REVEAL]);
    d.keys("escape");
    assert!(d.read(|s| s.popup.is_none()));

    // A right-click on a file: Open with ▸ its editors, Reveal in Finder, and
    // since the project is a Git repository, its links.
    let right_click = |d: &mut Driver, name: &str| {
        let key: &'static str = Box::leak(format!("file-row:{name}").into_boxed_str());
        let row = d.cx.debug_bounds(key).unwrap_or_else(|| panic!("{name} isn't in the Files page"));
        d.cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
        d.cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
        d.settle();
        row.center()
    };
    // The menu's top-left corner is where it was opened; Open with is its
    // third row, under the two that make new files and a rule. Hovering it
    // opens its submenu.
    let hover_first = |d: &mut Driver, at: Point<Pixels>| {
        d.cx.simulate_mouse_move(at + point(px(40.), px(18. + 2. * 28. + 9.)), None, Modifiers::none());
        d.settle();
    };
    let at = right_click(&mut d, "notes.go");
    let (items, _) = labels(&mut d).expect("a menu on the file");
    assert_eq!(items, ["New file…", "New folder…", "Open with", chat_core::platform::REVEAL, "Open in new window", "Pin tab", "Copy Path", "Copy Relative Path", "Copy link", "Copy permalink", chat_core::text!("Move to {TRASH}")]);
    hover_first(&mut d, at);
    let (_, sub) = labels(&mut d).unwrap();
    assert_eq!(sub.expect("the submenu opens"), ["Coder [img]", "Jotter"]);
    // The Files page is at the window's right edge: the submenu opens to the
    // menu's left rather than over it.
    let (menu, sub) = (d.cx.debug_bounds("menu").unwrap(), d.cx.debug_bounds("submenu").unwrap());
    assert!(!menu.intersects(&sub), "the submenu covers its menu: {menu:?} {sub:?}");
    // A press elsewhere closes it.
    d.cx.simulate_click(point(px(1.), px(300.)), Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.popup.is_none()));

    // On a folder, only editors that open folders.
    let at = right_click(&mut d, "src");
    hover_first(&mut d, at);
    let (_, sub) = labels(&mut d).expect("a menu on the folder");
    assert_eq!(sub.expect("the submenu opens"), ["Coder [img]"]);
    d.keys("escape");
    let ws = d.ws.clone();
    for (label, expected) in [("Copy Path", project.join("notes.go")), ("Copy Relative Path", PathBuf::from("notes.go"))] {
        right_click(&mut d, "notes.go");
        assert!(d.cx.update(|window, cx| {
            let menu = ws.read(cx).popup.clone().unwrap();
            menu.update(cx, |m, cx| m.pick(label, window, cx))
        }));
        d.settle();
        assert_eq!(d.cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), expected.to_str());
    }
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A right-click on a project offers the pictures in its files as its icon,
/// at the menu's foot; one picked is drawn on the rail and saved.
#[gpui::test]
fn offers_icons_found_in_the_project(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    std::fs::create_dir_all(project.join("public")).unwrap();
    std::fs::write(project.join("index.html"), r#"<link rel="icon" href="/favicon.svg">"#).unwrap();
    std::fs::write(project.join("public/favicon.svg"), r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#).unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    let at = d.read(|s| s.projects.iter().position(|p| p.path.as_deref() == Some(project.as_path())).unwrap());
    let key: &'static str = Box::leak(format!("project:{at}").into_boxed_str());
    let right_click = |d: &mut Driver| {
        let tile = d.cx.debug_bounds(key).expect("the project on the rail");
        d.cx.simulate_mouse_down(tile.center(), gpui::MouseButton::Right, Modifiers::none());
        d.cx.simulate_mouse_up(tile.center(), gpui::MouseButton::Right, Modifiers::none());
        d.wait("the project's menu", 10, |d| d.read(|s| s.popup.is_some()));
    };
    let labels = |d: &mut Driver| {
        let ws = d.ws.clone();
        d.cx.update(|_, cx| ws.read(cx).popup.clone().map(|m| m.read(cx).labels(cx).0)).unwrap()
    };

    right_click(&mut d);
    let items = labels(&mut d);
    assert_eq!(items[items.len() - 2..], ["Favicon [img]", "Choose image…"], "{items:?}");
    let ws = d.ws.clone();
    let picked = d.cx.update(|window, cx| {
        let menu = ws.read(cx).popup.clone().unwrap();
        menu.update(cx, |m, cx| m.pick("Favicon", window, cx))
    });
    assert!(picked);
    d.settle();
    let favicon = project.join("public/favicon.svg");
    assert_eq!(d.read(|s| s.projects[at].icon.clone()), Some(favicon.clone()));
    assert_eq!(d.read(|s| s.settings.projects.iter().find(|p| p.path == project).and_then(|p| p.icon.clone())), Some(favicon));

    // Picked, it can be put back to the initials.
    right_click(&mut d);
    assert!(labels(&mut d).contains(&"Unset [heading]".to_string()));
    let picked = d.cx.update(|window, cx| {
        let menu = ws.read(cx).popup.clone().unwrap();
        menu.update(cx, |m, cx| m.pick("Unset", window, cx))
    });
    assert!(picked);
    d.settle();
    assert_eq!(d.read(|s| s.projects[at].icon.clone()), None);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A file tab moves into a window of its own and back; the file stays open
/// (lines, server) while either shows it, and is let go once neither does.
#[gpui::test]
fn detaches_a_file_into_its_own_window(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let file = project.join("src/util.rs");
    let opened = file.clone();
    d.act(move |s, cx| s.open(TabKind::File(opened), cx));
    let tab = d.read(|s| s.tabs.iter().position(|t| t.kind == TabKind::File(file.clone()))).expect("a tab for the file");

    d.act(move |s, cx| s.detach(tab, cx));
    d.settle();
    assert!(d.read(|s| !s.tabs.iter().any(|t| t.kind == TabKind::File(file.clone()))), "the tab left the strip");
    assert!(d.read(|s| s.in_popout(&file) && matches!(s.files.get(&file), Some(Ok(_)))), "the file is still open, in its window");
    let window = d.read(|s| s.popouts[0].window).expect("its window is open");
    assert_eq!(d.cx.update(|_, cx| cx.windows().len()), 2);

    // Opening it again brings its window forward rather than adding a tab.
    let again = file.clone();
    d.act(move |s, cx| s.open(TabKind::File(again), cx));
    assert!(d.read(|s| !s.tabs.iter().any(|t| t.kind == TabKind::File(file.clone()))));
    let again = file.clone();
    d.act(move |s, cx| s.open_detached(again, cx));
    d.settle();
    assert_eq!(d.cx.update(|_, cx| cx.windows().len()), 2, "one window per file");

    // Back to a tab: the window closes, the file stays open in the tab.
    let back = file.clone();
    d.act(move |s, cx| s.attach(back, cx));
    d.settle();
    assert_eq!(d.cx.update(|_, cx| cx.windows().len()), 1);
    assert!(d.read(|s| s.tabs.iter().any(|t| t.kind == TabKind::File(file.clone())) && s.files.contains_key(&file)));

    // Closing a detached window lets the file go.
    let tab = d.read(|s| s.tabs.iter().position(|t| t.kind == TabKind::File(file.clone()))).unwrap();
    d.act(move |s, cx| s.detach(tab, cx));
    d.settle();
    let window = d.read(|s| s.popouts.first().and_then(|p| p.window)).filter(|w| *w != window).expect("a new window");
    d.cx.update(|_, cx| window.update(cx, |_, window, _| window.remove_window()).unwrap());
    d.settle();
    assert!(d.read(|s| s.popouts.is_empty() && !s.files.contains_key(&file)), "nothing holds the file anymore");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A window of its own holds several tabs: files from the main window and
/// from Finder, and threads. Tabs move between windows, and a window closes
/// with its last tab.
#[gpui::test]
fn popout_windows_hold_tabs(cx: &mut TestAppContext) {
    use super::detached::PopTab;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (util, main) = (project.join("src/util.rs"), project.join("src/main.rs"));
    let windows = |d: &mut Driver| d.cx.update(|_, cx| cx.windows().len());

    let first = util.clone();
    d.act(move |s, cx| s.open_detached(first, cx));
    d.settle();
    let id = d.read(|s| s.popouts[0].id);

    // Dropped from Finder: a tab in the same window. Folders are passed over.
    let dropped = vec![main.clone(), project.join("src")];
    d.act(move |s, cx| s.drop_paths(id, &dropped, cx));
    d.settle();
    assert_eq!(windows(&mut d), 2, "no new window");
    assert_eq!(d.read(|s| s.popouts[0].tabs.clone()), vec![PopTab::File(util.clone()), PopTab::File(main.clone())]);
    assert_eq!(d.read(|s| s.popouts[0].active), 1, "the dropped file shows");

    // A main-window tab dropped on the window lands in it, and leaves the strip.
    let opened = project.join("Cargo.toml");
    std::fs::write(&opened, "[package]\n").unwrap();
    let tab = opened.clone();
    d.act(move |s, cx| s.open(TabKind::File(tab), cx));
    let dropped = vec![opened.clone()];
    d.act(move |s, cx| s.drop_paths(id, &dropped, cx));
    d.settle();
    assert_eq!(d.read(|s| s.popouts[0].tabs.len()), 3);
    assert!(d.read(|s| !s.tabs.iter().any(|t| t.kind == TabKind::File(opened.clone()))), "moved, not copied");

    // A thread joins as a tab, and shows its transcript and composer.
    let mut thread = None;
    d.act(|s, _| thread = s.fresh_thread(s.project));
    let thread = thread.expect("a saved id");
    d.act(move |s, cx| s.show_tab(PopTab::Thread(thread), Some(id), None, cx));
    d.settle();
    assert_eq!(d.read(|s| s.popouts[0].tabs.last().cloned()), Some(PopTab::Thread(thread)));
    assert!(d.read(|s| s.popouts[0].inputs.contains_key(&thread)), "its composer, made in its window");

    // A file's tab dragged out and let go where nothing takes it: a window of its own.
    let drag = |path: &PathBuf, from: usize| super::detached::NativeDrag {
        paths: vec![path.clone()],
        tab: Some((PopTab::File(path.clone()), Some(from))),
        from_files: false,
    };
    let torn = drag(&main, id);
    d.act(move |s, cx| {
        s.native_drag = Some(torn);
        s.native_drag_ended(false, (200., 200.), cx);
    });
    d.settle();
    assert_eq!(windows(&mut d), 3);
    assert_eq!(d.read(|s| s.popout_with(&PopTab::File(main.clone()))), d.read(|s| Some(s.popouts[1].id)));
    let other = d.read(|s| s.popouts[1].id);

    // Taken by Finder or an app: a copy went there, and the tab stays.
    let taken = drag(&util, id);
    d.act(move |s, cx| {
        s.native_drag = Some(taken);
        s.native_drag_ended(true, (0., 0.), cx);
    });
    d.settle();
    assert_eq!(d.read(|s| s.popout_with(&PopTab::File(util.clone()))), Some(id));

    // Its window's only tab, let go over nothing again: it stays put.
    let alone = drag(&main, other);
    d.act(move |s, cx| {
        s.native_drag = Some(alone);
        s.native_drag_ended(false, (0., 0.), cx);
    });
    d.settle();
    assert_eq!(windows(&mut d), 3);

    // Let go on the main window's tab strip: back in a tab, and its window closes.
    let back = vec![main.clone()];
    d.act(move |s, cx| s.drop_on_strip(&back, cx));
    d.settle();
    assert_eq!(windows(&mut d), 2);
    assert!(d.read(|s| s.tabs.iter().any(|t| t.kind == TabKind::File(main.clone()))));
    let tab = d.read(|s| s.tabs.iter().position(|t| t.kind == TabKind::File(main.clone()))).unwrap();
    d.act(move |s, cx| s.close(tab, cx));

    // Closing tabs one by one: the window goes with the last, and the files with it.
    for _ in 0..3 {
        let here = d.read(|s| s.popouts[0].window.unwrap());
        d.act(move |s, cx| s.close_popout_tab(id, 0, here, cx));
        d.settle();
    }
    assert_eq!(windows(&mut d), 1);
    assert!(d.read(|s| s.popouts.is_empty() && !s.files.contains_key(&util) && !s.files.contains_key(&main)));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A row of the Files page dragged the way macOS drags files comes back to
/// the page as a drop from Finder would; let go on a folder there, it moves
/// rather than copies. A drop from Finder itself still copies.
#[gpui::test]
fn files_dragged_within_the_page_move(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (file, into) = (project.join("src/util.rs"), project.join("docs"));
    std::fs::create_dir_all(&into).unwrap();
    let ws = d.ws.clone();
    let dragged = vec![file.clone()];
    let (paths, dir) = (dragged.clone(), into.clone());
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.native_drag = Some(super::detached::NativeDrag { paths: dragged, tab: None, from_files: true });
            s.drop_files(paths, dir, window, cx);
        })
    });
    d.settle();
    assert!(!file.exists() && into.join("util.rs").exists(), "moved, not copied");

    // From elsewhere: copied in, the original left where it was.
    let outside = project.parent().unwrap().join("notes.txt");
    std::fs::write(&outside, "hi").unwrap();
    let (paths, dir) = (vec![outside.clone()], into.clone());
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.native_drag = None;
            s.drop_files(paths, dir, window, cx);
        })
    });
    d.settle();
    assert!(outside.exists() && into.join("notes.txt").exists(), "copied");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ ⇧ N opens a window on a new thread, which ⌘ N in the main window
/// doesn't take over; what's typed there goes to that thread.
#[gpui::test]
fn new_window_holds_a_new_thread(cx: &mut TestAppContext) {
    use super::detached::PopTab;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.new_window(&crate::NewWindow, window, cx)));
    d.settle();
    assert_eq!(d.cx.update(|_, cx| cx.windows().len()), 2);
    let Some(PopTab::Thread(row)) = d.read(|s| s.popouts[0].tabs.first().cloned()) else { panic!("a thread tab") };
    assert!(d.read(|s| s.current_thread().and_then(|t| t.stored) != Some(row)), "the main window's chat stays where it was");
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.new_thread(&crate::NewThread, window, cx)));
    assert!(d.read(|s| s.current_thread().and_then(|t| t.stored) != Some(row)), "a blank thread in a window isn't taken for ⌘ N");

    // Typed in its window, sent to its thread.
    let input = d.read(|s| s.popouts[0].inputs.get(&row).cloned()).expect("its composer");
    d.cx.update(|window, cx| {
        input.update(cx, |i, cx| i.set_value("hello there", window, cx));
        ws.update(cx, |s, cx| s.submit_thread_input(row, input.clone(), window, cx));
    });
    d.settle();
    let sent = d.read(|s| {
        let (p, i) = s.thread_by_row_anywhere(row).unwrap();
        s.projects[p].threads[i].blocks.iter().any(|b| matches!(b, crate::model::Block::User(m) if m.text.as_ref() == "hello there"))
    });
    assert!(sent, "the message went to the window's thread");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Editing a file, which always shows in an editor: what's typed is saved
/// as the setting says — on leaving the editor, after a pause, or with ⌘ S —
/// and a change on disk under unsaved edits asks rather than overwrites.
#[gpui::test]
fn edits_and_saves_files(cx: &mut TestAppContext) {
    use crate::settings::SaveMode;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let file = project.join("src/util.rs");
    let opened = file.clone();
    d.act(move |s, cx| s.open(TabKind::File(opened), cx));
    let disk = || std::fs::read_to_string(project.join("src/util.rs")).unwrap();
    let typed = |d: &mut Driver, text: &'static str| {
        let ws = d.ws.clone();
        let path = project.join("src/util.rs");
        d.cx.update(|window, cx| {
            let input = ws.read(cx).edits[&path].input.clone();
            input.update(cx, |s, cx| s.insert(text, window, cx));
        });
        d.settle();
    };
    let dirty = |d: &mut Driver| {
        let path = d.read(|s| s.edits.keys().next().cloned()).expect("an editor");
        d.read(move |s| s.edits[&path].dirty)
    };
    // Away from the editor: the workspace takes the keys back.
    let blur = |d: &mut Driver| {
        let ws = d.ws.clone();
        d.cx.update(|window, cx| ws.read(cx).focus.clone().focus(window, cx));
        d.settle();
    };

    // Focus only comes and goes in the window in front.
    d.cx.update(|window, _| window.activate_window());
    d.settle();
    // On focus change, the default. A file opens in its editor; a click puts
    // the keys there.
    assert!(d.read(|s| s.editing(&file)), "the file shows in an editor");
    d.click(0, 0, Modifiers::none());
    typed(&mut d, "// one\n");
    assert!(dirty(&mut d));
    assert_eq!(disk(), UTIL, "nothing is written while the editor has focus");
    blur(&mut d);
    assert!(disk().starts_with("// one\n"), "leaving the editor saves");
    assert!(!dirty(&mut d));
    assert!(d.read(|s| matches!(s.files.get(&file), Some(Ok(v)) if v.text.starts_with("// one"))), "the view reads the saved text");

    // Only with ⌘ S.
    d.act(|s, _| s.settings.save_mode = SaveMode::Manual);
    typed(&mut d, "// two\n");
    blur(&mut d);
    assert!(!disk().contains("// two") && dirty(&mut d), "leaving doesn't save");
    d.keys("cmd-s");
    assert!(disk().contains("// two") && !dirty(&mut d), "⌘ S does");

    // Changed on disk under unsaved edits: marked, not overwritten either way.
    typed(&mut d, "// mine\n");
    std::fs::write(&file, "// theirs\n").unwrap();
    d.act(|s, cx| s.lsp_sync(cx));
    assert!(d.read(|s| s.edits[&file].conflict), "the conflict shows");
    assert_eq!(disk(), "// theirs\n");
    let kept = file.clone();
    d.act(move |s, cx| s.keep_edit(&kept, cx));
    d.keys("cmd-s");
    assert!(disk().contains("// mine") && !disk().contains("theirs"), "kept edits save over the disk's");

    // Without unsaved edits the editor takes the new text.
    std::fs::write(&file, "// fresh\n").unwrap();
    d.act(|s, cx| s.lsp_sync(cx));
    d.settle();
    assert_eq!(d.cx.update(|_, cx| d.ws.read(cx).edits[&file].input.read(cx).value().to_string()), "// fresh\n");

    // After a delay.
    d.act(|s, _| {
        s.settings.save_mode = SaveMode::AfterDelay;
        s.settings.save_delay_ms = Some(100);
    });
    typed(&mut d, "// later\n");
    assert!(!disk().contains("later"));
    // Test timers keep their own clock.
    d.cx.executor().advance_clock(Duration::from_millis(150));
    d.settle();
    assert!(disk().contains("// later"), "the pause saves");

    // Closing its tab lets the editor go.
    let tab = d.read(|s| s.tabs.iter().position(|t| t.kind == TabKind::File(file.clone()))).unwrap();
    d.act(move |s, cx| s.close(tab, cx));
    assert!(d.read(|s| !s.editing(&file)));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// What the viewer drew around code, now in the editor: Git's change bars,
/// with a change's old lines shown inline on a click; picking lines in the
/// gutter to add to the chat; blame; the right-click menu.
#[gpui::test]
fn finds_in_the_file_showing(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    let main_rs = project.join("src/main.rs");
    let opened = main_rs.clone();
    d.act(move |s, cx| s.open(TabKind::File(opened), cx));
    d.wait("the editor", 10, |d| d.read(|s| s.editing(&main_rs)));
    d.settle();
    // The editor doesn't have the keys yet: ⌘ F is still the file's.
    d.cx.update(|window, cx| ws.read(cx).focus.clone().focus(window, cx));
    d.keys("cmd-f");
    d.settle();
    assert_eq!(d.active(), TabKind::File(main_rs.clone()), "⌘ F left the file for the chat");
    assert!(!d.read(|s| s.thread_find_open), "⌘ F in a file opened the thread's find");
    let editor = d.read(|s| s.edits[&main_rs].input.clone());
    let on_text = d.cx.update(|window, cx| gpui::Focusable::focus_handle(editor.read(cx), cx).is_focused(window));
    assert!(d.cx.update(|_, cx| editor.read(cx).search_session().open) && !on_text, "the editor's find didn't open, or the text kept the keys");
    // What's typed is what's looked for.
    d.keys("f n");
    d.settle();
    assert_eq!(d.cx.update(|_, cx| editor.read(cx).search_session().query.to_string()), "fn", "the editor's find didn't take the keys");
    // A bar over the editor's corner, not a strip across it.
    let bar = d.cx.debug_bounds("search-panel").expect("the editor's find bar");
    let pane = d.cx.debug_bounds("file-editor").expect("the editor");
    assert!(bar.size.width < pane.size.width && bar.right() < pane.right() && bar.right() > pane.center().x, "{bar:?} in {pane:?}");
    assert!(bar.top() > pane.top() && bar.size.height < px(40.), "{bar:?} in {pane:?}");
    // In the chat it's the thread's, as before.
    d.keys("escape");
    d.act(|s, cx| s.open(TabKind::Chat, cx));
    d.settle();
    d.cx.update(|window, cx| ws.read(cx).composer.clone().update(cx, |c, cx| c.focus(window, cx)));
    d.keys("cmd-f");
    assert!(d.read(|s| s.thread_find_open));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn decorates_the_editor(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let main_rs = project.join("src/main.rs");
    let opened = main_rs.clone();
    d.act(move |s, cx| s.open(TabKind::File(opened), cx));
    d.wait("Git's marks", 10, |d| d.read(|s| s.file_git.contains_key(&project.join("src/main.rs"))));
    let bounds = |d: &mut Driver, key: String| {
        let key: &'static str = Box::leak(key.into_boxed_str());
        d.cx.debug_bounds(key)
    };

    // `unused` was removed above row 4 and `again` added at row 5: bars for both.
    assert!(bounds(&mut d, "change-bar:5".into()).is_some(), "a bar for the added line");
    let bar = bounds(&mut d, "change-bar:4".into()).expect("a bar where a line was removed");
    let before = d.point(5, 1);
    let line = d.point(6, 1).y - before.y;
    d.cx.simulate_click(bar.center(), Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.hunks_open.get(&project.join("src/main.rs")).is_some_and(|o| !o.is_empty())), "the change opens");
    // HEAD's line shows above, as a row of its own: the code below moves down one.
    let after = d.point(5, 1);
    assert!((after.y - before.y - line).abs() < px(1.), "moved {:?} for a {line:?} row", after.y - before.y);
    let old = bounds(&mut d, format!("change-bar:{}", 10_000 + 4)).expect("the old line's bar");
    // A click on the old line's bar closes it again.
    d.cx.simulate_click(old.center(), Modifiers::none());
    d.settle();
    assert!((d.point(5, 1).y - before.y).abs() < px(1.), "closed again");

    // Lines picked in the gutter, then added to the chat.
    let first = bounds(&mut d, "code-gutter:2".into()).expect("a gutter on row 2");
    d.cx.simulate_click(first.center(), Modifiers::none());
    let last = bounds(&mut d, "code-gutter:3".into()).unwrap();
    d.cx.simulate_click(last.center(), Modifiers::shift());
    d.settle();
    let rows = d.read(|s| s.line_selection.as_ref().map(|l| l.rows()));
    assert_eq!(rows, Some(2..=3));
    // ⌘ L opens a box to comment on them; ↵ puts the comment in the draft.
    d.keys("cmd-l");
    d.settle();
    assert!(d.read(|s| s.comment.is_some()), "a comment box opens");
    assert!(d.cx.debug_bounds("comment-box").is_some(), "and is drawn");
    d.cx.simulate_input("Name this");
    d.keys("enter");
    d.settle();
    assert!(d.read(|s| s.comment.is_none()), "added, the box goes");
    let composer = d.read(|s| s.composer.clone());
    let chips = d.cx.update(|_, cx| composer.read(cx).chips().to_vec());
    assert_eq!(chips.len(), 1, "the lines went to the composer");
    assert!(chips[0].sent.trim_end().ends_with("Name this"), "with the comment after them: {:?}", chips[0].sent);
    let comment = super::mentions::Comment::from_reference(&chips[0].reference).expect("the chip keeps the comment");
    assert_eq!(comment.text, "Name this");
    assert!(matches!(d.active(), TabKind::File(_)), "the file stays showing");

    // Typing moves the marks along with the text.
    let opened = main_rs.clone();
    d.act(move |s, cx| s.open(TabKind::File(opened), cx));
    d.click(0, 0, Modifiers::none());
    let ws = d.ws.clone();
    let path = main_rs.clone();
    d.cx.update(|window, cx| {
        let input = ws.read(cx).edits[&path].input.clone();
        input.update(cx, |s, cx| s.insert("// new\n", window, cx));
    });
    d.cx.executor().advance_clock(Duration::from_millis(200));
    d.settle();
    let marks = d.read(|s| s.file_git[&project.join("src/main.rs")].marks.iter().take(7).cloned().collect::<Vec<_>>());
    assert_eq!(marks[0], Some(crate::git::Mark::Added), "the typed line is marked: {marks:?}");
    assert!(marks[1..5].iter().all(Option::is_none) && marks[5].is_some() && marks[6].is_some(), "the change moved down a row: {marks:?}");

    // The right-click menu.
    let at = d.point(1, 1);
    d.cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    d.cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.popup_anchor), Some("code-menu"));
    let labels = |d: &mut Driver| {
        let ws = d.ws.clone();
        d.cx.update(|_, cx| ws.read(cx).popup.clone().map(|m| m.read(cx).labels(cx).0)).unwrap_or_default()
    };
    let menu = labels(&mut d);
    assert_eq!(menu[..4], ["Cut", "Copy", "Paste", "Select All"], "the edits lead the menu: {menu:?}");
    assert!(menu.iter().any(|l| l == "Copy link to line"), "the links follow: {menu:?}");
    d.keys("escape");

    // Its edits work on the editor's text, and the caret stays in the editor.
    let input = d.read(|s| s.edits[&main_rs].input.clone());
    let text = |d: &mut Driver| d.cx.update(|_, cx| input.read(cx).value().to_string());
    let before = text(&mut d);
    d.cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
    let pick = |d: &mut Driver, label: &str| {
        d.cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        d.cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        d.settle();
        // Down to the item among those that can be picked.
        let ws = d.ws.clone();
        let menu = d.cx.update(|_, cx| ws.read(cx).popup.clone().expect("the menu is open"));
        let steps = d.cx.update(|window, cx| menu.update(cx, |m, cx| m.pick(label, window, cx)));
        assert!(steps, "{label} can be picked");
        d.settle();
        assert!(d.read(|s| s.popup.is_none()), "{label} closes the menu");
    };
    pick(&mut d, "Select All");
    pick(&mut d, "Cut");
    assert_eq!(text(&mut d), "", "all of it was cut");
    assert_eq!(d.cx.read_from_clipboard().and_then(|c| c.text()), Some(before.clone()));
    pick(&mut d, "Paste");
    assert_eq!(text(&mut d), before, "and pasted back");
    d.keys("x");
    assert_eq!(text(&mut d), format!("{before}x"), "typing goes on in the editor");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Blame's card stays while the pointer crosses over to it, and its hash
/// opens the commit graph at that commit, with its files and their diffs.
#[gpui::test]
fn blame_leads_to_the_commit_graph(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let main_rs = project.join("src/main.rs");
    let opened = main_rs.clone();
    d.act(move |s, cx| s.open(TabKind::File(opened), cx));
    let root = project.clone();
    d.wait("Git's blame and status", 10, |d| d.read(|s| s.file_git.contains_key(&root.join("src/main.rs")) && s.repo_root_of(&root.join("src/main.rs")).is_some()));
    // The cursor on a committed line: its blame shows after it.
    d.click(0, 0, Modifiers::none());
    let note = d.cx.debug_bounds("blame-note").expect("blame after the cursor's line");
    d.cx.simulate_mouse_move(note.center(), None, Modifiers::none());
    d.cx.executor().advance_clock(Duration::from_millis(400));
    d.settle();
    let card = d.cx.debug_bounds("blame-card").expect("the card opens on the note");
    // Crossing over to it keeps it open.
    d.cx.simulate_mouse_move(card.center(), None, Modifiers::none());
    d.cx.executor().advance_clock(Duration::from_millis(600));
    d.settle();
    assert!(d.cx.debug_bounds("blame-card").is_some(), "the card stays under the pointer");
    let sha = d.cx.debug_bounds("blame-card-sha").expect("the commit's hash");
    d.cx.simulate_click(sha.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.active(), TabKind::Commits(project.clone()));
    assert!(d.read(|s| s.blame_cards.card.is_none()), "the card goes");
    let head = String::from_utf8(std::process::Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&project).output().unwrap().stdout).unwrap().trim().to_owned();
    let root = project.clone();
    d.wait("the commit's first file's diff", 10, |d| {
        d.read(|s| {
            let h = &s.histories[&root];
            h.selected.as_deref() == Some(head.as_str()) && h.file.as_ref().is_some_and(|f| h.diffs.contains_key(&(head.clone(), f.clone())))
        })
    });
    assert!(d.cx.debug_bounds("commit-row:0").is_some(), "the graph lists the commit");
    // The root commit's files are all new: their diff is all additions.
    let file = d.read(|s| s.histories[&project].file.clone().unwrap());
    let source = LineSource::Commit(project.clone(), head.clone(), file);
    let (old, new) = d.read(|s| s.diff_sides(&source).expect("text"));
    assert!(old.is_empty() && !new.is_empty());
    // "Open diff" puts the file's change in a tab of its own.
    let file = d.read(|s| s.histories[&project].file.clone().unwrap());
    let (root, sha, opened) = (project.clone(), head.clone(), file.clone());
    d.act(move |s, cx| s.open_commit_diff(root, sha, opened, cx));
    assert_eq!(d.active(), TabKind::CommitDiff(project.clone(), head.clone(), file));
    assert!(d.cx.debug_bounds("commit-diff-sha").is_some(), "the tab names its commit");
    // Its hash leads back to the graph.
    let sha = d.cx.debug_bounds("commit-diff-sha").unwrap();
    d.cx.simulate_click(sha.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.active(), TabKind::Commits(project.clone()));
    // A second click on the listed commit closes its detail.
    let row = d.cx.debug_bounds("commit-row:0").unwrap();
    d.cx.simulate_click(row.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.histories[&project].selected.clone()), None);

    // A second commit on a branch of its own.
    sh(&project, &["git", "checkout", "-qb", "side"]);
    sh(&project, &["git", "-c", "user.name=Ada Lovelace", "-c", "user.email=ada@example.com", "commit", "-qam", "tune the engine"]);
    sh(&project, &["git", "checkout", "-q", "-"]);
    let root = project.clone();
    d.act(move |s, cx| s.refresh_histories(cx));
    d.wait("the new commit", 10, |d| d.read(|s| matches!(&s.histories[&root].log, Some(Ok(l)) if l.commits.len() == 2)));
    assert!(d.read(|s| s.histories[&project].branches.contains(&"side".to_string())));
    // Enter in the search picks the commit it finds.
    let search = d.read(|s| s.history_search.clone());
    d.cx.update(|window, cx| search.update(cx, |i, cx| i.set_value("engine", window, cx)));
    d.act(|s, cx| s.next_commit_match(false, cx));
    let side = String::from_utf8(std::process::Command::new("git").args(["rev-parse", "side"]).current_dir(&project).output().unwrap().stdout).unwrap().trim().to_owned();
    assert_eq!(d.read(|s| s.histories[&project].selected.clone()), Some(side));
    // One branch at a time: the side branch has both commits, HEAD's only the first.
    let root = project.clone();
    d.act(move |s, cx| s.pick_branch(&root, Some("side".into()), cx));
    let root = project.clone();
    d.wait("the branch's history", 10, |d| d.read(|s| matches!(&s.histories[&root].log, Some(Ok(l)) if l.commits.len() == 2)));
    let root = project.clone();
    d.act(move |s, cx| s.pick_branch(&root, Some("HEAD".into()), cx));
    let root = project.clone();
    d.wait("HEAD's history", 10, |d| d.read(|s| matches!(&s.histories[&root].log, Some(Ok(l)) if l.commits.len() == 1)));
    // Fetching with no remotes is a quiet success.
    let root = project.clone();
    d.act(move |s, cx| s.fetch_history(&root, cx));
    let root = project.clone();
    d.wait("the fetch", 10, |d| d.read(|s| !s.histories[&root].fetching));
    assert!(d.read(|s| s.git_errors.is_empty()), "nothing failed");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Typing on the chat with nothing focused starts the message in the composer;
/// shortcuts still go where they did.
#[gpui::test]
fn typing_fills_the_composer(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    assert_eq!(d.active(), TabKind::Chat);
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.read(cx).focus.clone().focus(window, cx));
    d.settle();
    d.keys("h i");
    let (value, focused) = d.cx.update(|window, cx| {
        let c = ws.read(cx).composer.read(cx);
        (c.value().to_string(), gpui::Focusable::focus_handle(c, cx).is_focused(window))
    });
    assert_eq!(value, "hi");
    assert!(focused, "the composer takes the cursor");

    // Pasting does the same, adding to what's there.
    d.cx.update(|window, cx| ws.read(cx).focus.clone().focus(window, cx));
    d.cx.write_to_clipboard(gpui::ClipboardItem::new_string(" there".into()));
    d.keys("cmd-v");
    let value = d.cx.update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    assert_eq!(value, "hi there");

    // A right-click on the selected text opens the edit menu and keeps the selection.
    d.keys("cmd-a");
    let at = d.cx.debug_bounds("composer-text").expect("the composer is drawn").center();
    d.cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    d.cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.popup_anchor), Some("composer-menu"));
    assert!(d.cx.update(|_, cx| ws.read(cx).composer.read(cx).has_selection()), "the selection stays for the menu");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The commit message field takes a click and the typing after it, with the
/// chat showing as with any other tab.
#[gpui::test]
fn commit_field_takes_typing_beside_the_chat(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.side_open = true;
        s.side = super::Side::Changes;
        s.refresh_git(cx);
    });
    d.wait("the repository's state", 10, |d| d.read(|s| s.git_snapshot().is_some()));
    assert_eq!(d.active(), TabKind::Chat);
    let ws = d.ws.clone();
    let field = d.cx.debug_bounds("commit-field").expect("the commit field is drawn");
    d.cx.simulate_mouse_down(field.center(), MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(field.center(), MouseButton::Left, Modifiers::none());
    d.settle();
    let focused = d.cx.update(|window, cx| gpui::Focusable::focus_handle(ws.read(cx).commit_message.read(cx), cx).is_focused(window));
    assert!(focused, "a click puts the caret in the commit field");
    d.keys("f i x");
    let (commit, composer) = d.cx.update(|_, cx| {
        let s = ws.read(cx);
        (s.commit_message.read(cx).value().to_string(), s.composer.read(cx).value().to_string())
    });
    assert_eq!((commit.as_str(), composer.as_str()), ("fix", ""), "typing goes to the commit message");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A submodule shows in its parent as one row saying what changed in it, is
/// listed under the parent in the repository menu, and opens from its row as
/// a repository of its own, warning that its detached `HEAD` is on no branch
/// and checking out the branch already there.
#[gpui::test]
fn submodule_opens_from_its_row(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let git = |dir: &Path, args: &[&str]| {
        let mut all = vec!["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "protocol.file.allow=always", "-c", "commit.gpgsign=false"];
        all.extend_from_slice(args);
        sh(dir, &all);
    };
    let source = project.parent().unwrap().join("kit-source");
    std::fs::create_dir_all(&source).unwrap();
    git(&source, &["init", "-q", "-b", "main"]);
    std::fs::write(source.join("lib.rs"), "one\n").unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-qm", "one"]);
    git(&project, &["submodule", "add", "-q", source.to_str().unwrap(), "kit"]);
    git(&project, &["commit", "-qm", "kit"]);
    // A new commit in the submodule, checked out detached as `submodule update` leaves it.
    let kit = project.join("kit");
    std::fs::write(kit.join("lib.rs"), "two\n").unwrap();
    git(&kit, &["commit", "-qam", "two"]);
    git(&kit, &["checkout", "-q", "--detach"]);
    // A branch too long for the repository menu's row.
    git(&project, &["checkout", "-qb", "someone/a-branch-with-a-name-far-too-long-for-the-menu"]);

    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.side_open = true;
        s.side = super::Side::Changes;
        s.refresh_git(cx);
    });
    d.wait("the parent's state", 10, |d| d.read(|s| s.git_snapshot().is_some_and(|g| !g.submodules.is_empty())));
    let row = d.cx.debug_bounds("git-submodule kit").expect("the submodule has a row");
    let summary = d.read(|s| s.git_snapshot().unwrap().entries.iter().find_map(|e| e.submodule.as_ref().map(|m| m.summary())));
    assert_eq!(summary.as_deref(), Some("1 new commit"));
    // One project folder, but a submodule: the repository menu shows.
    let button = d.cx.debug_bounds("git-repo-button").expect("the repository menu shows for a submodule");
    d.cx.simulate_click(button.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.popup_anchor), Some("repo"));
    // The long branch gives way; the folder's name keeps its width.
    let label = d.cx.debug_bounds("menu-label demo").expect("the folder is listed");
    assert!(label.size.width >= px(24.), "the folder's name is cut short: {label:?}");
    d.keys("escape");

    d.cx.simulate_click(row.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.git_folder()), Some(kit.clone()), "the row opens the submodule");
    d.wait("the submodule's state", 10, |d| d.read(|s| s.git_snapshot().is_some_and(|g| g.root == kit)));
    assert!(d.read(|s| s.git_snapshot().unwrap().detached));
    let checkout = d.cx.debug_bounds("git-checkout-head-branch").expect("a detached HEAD offers its branch");
    d.cx.simulate_click(checkout.center(), Modifiers::none());
    d.wait("the branch checked out", 10, |d| d.read(|s| s.git_snapshot().is_some_and(|g| !g.detached && g.branch == "main")));
    assert!(d.cx.debug_bounds("git-checkout-head-branch").is_none(), "the warning goes with the detached HEAD");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A chip in the composer is one piece: the caret steps over it, Backspace
/// takes it whole, undo brings it back, and a copy pastes back as a chip.
#[gpui::test]
fn composer_chips_edit_as_one_piece(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let composer = d.read(|s| s.composer.clone());
    d.cx.update(|window, cx| composer.update(cx, |c, cx| c.focus(window, cx)));
    d.keys("s e e space");
    let chip = super::mentions::path_mention(&project.join("src/main.rs"), Some(&project));
    d.cx.update(|window, cx| d.ws.clone().update(cx, |s, cx| s.place_mention(chip, window, cx)));
    d.keys("n o w");
    d.settle();
    let state = |d: &mut Driver| d.cx.update(|_, cx| {
        let c = composer.read(cx);
        (c.value().replace(super::composer::doc::OBJ, "#"), c.chips().len())
    });
    assert_eq!(state(&mut d), ("see # now".to_string(), 1));
    let sent = d.cx.update(|_, cx| super::composer_view::replace_file_mentions(&composer.read(cx).content().trimmed(), super::composer_view::Mentions::Paths));
    assert_eq!(sent, "see @src/main.rs now");

    // Four steps back from the end land just after the chip; one more passes it.
    d.keys("left left left left backspace");
    assert_eq!(state(&mut d), ("see  now".to_string(), 0));
    d.keys("cmd-z");
    assert_eq!(state(&mut d), ("see # now".to_string(), 1));

    // Word moves treat the chip as a word.
    d.keys(if cfg!(target_os = "macos") { "cmd-right alt-left alt-left alt-shift-right" } else { "end ctrl-left ctrl-left ctrl-shift-right" });
    let selected = d.cx.update(|_, cx| composer.read(cx).selected());
    assert_eq!((selected.text.as_str(), selected.chips.len()), (super::composer::doc::OBJ_STR, 1), "the chip alone is selected");

    // Copied with the rest of the text, it pastes back as a chip.
    d.keys("cmd-a cmd-c cmd-right cmd-v");
    assert_eq!(state(&mut d), ("see # nowsee # now".to_string(), 2));

    // Picking from the @ menu with Enter adds a chip rather than sending.
    d.cx.update(|window, cx| composer.update(cx, |c, cx| c.set_value("", window, cx)));
    d.keys("@ u t i");
    d.wait("the file index", 10, |d| d.read(|s| !s.mention_indexing && s.mention_index.is_some()));
    d.settle();
    d.keys("enter");
    assert_eq!(state(&mut d), ("# ".to_string(), 1));
    assert_eq!(d.cx.update(|_, cx| composer.read(cx).chips()[0].label.clone()), "util.rs");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Hovering an image's chip shows the picture; text chips show nothing, and
/// moving off the chip puts it away.
#[gpui::test]
fn image_chips_preview_on_hover(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let picture = project.join("shot.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 40, 40, 255])).save(&picture).unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    let composer = d.read(|s| s.composer.clone());
    d.cx.update(|window, cx| composer.update(cx, |c, cx| c.focus(window, cx)));
    let text = super::mentions::path_mention(&project.join("src/main.rs"), Some(&project));
    let shot = super::mentions::path_mention(&picture, Some(&project));
    assert_eq!(shot.image.as_deref(), Some(picture.as_path()));
    assert!(text.image.is_none());
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.update(cx, |s, cx| {
        s.place_mention(text, window, cx);
        s.place_mention(shot, window, cx);
    }));
    d.settle();
    let at = |d: &mut Driver, i: usize| d.cx.update(|_, cx| composer.read(cx).chip_box(i)).expect("the chip was painted").center();
    let previewing = |d: &mut Driver| d.cx.update(|_, cx| composer.read(cx).previewing());

    let over_text = at(&mut d, 0);
    d.cx.simulate_mouse_move(over_text, None, Modifiers::none());
    d.settle();
    assert_eq!(previewing(&mut d), None, "a source file has no preview");

    let over_image = at(&mut d, 1);
    d.cx.simulate_mouse_move(over_image, None, Modifiers::none());
    d.settle();
    assert_eq!(previewing(&mut d), Some(picture.clone()));

    d.cx.simulate_mouse_move(over_image + gpui::point(px(0.), px(-200.)), None, Modifiers::none());
    d.settle();
    assert_eq!(previewing(&mut d), None, "leaving the composer hides it");

    // Sent, the image's chip in the thread previews it too; the file's doesn't.
    use crate::model::{Block, Message};
    let shown = d.cx.update(|_, cx| super::composer_view::replace_file_mentions(&composer.read(cx).content(), super::composer_view::Mentions::Chips));
    d.act(move |s, cx| {
        s.start_thread(cx);
        s.current_thread_mut().unwrap().blocks.push(Block::User(Message { text: shown.clone().into(), at: None, from: Default::default() }));
        s.composer.update(cx, |c, cx| c.set_content(Default::default(), cx));
    });
    d.settle();
    let _ = chat_widgets::md::peekable_chips();
    d.cx.update(|window, _| window.refresh());
    d.settle();
    let (mut chips, _) = chat_widgets::md::peekable_chips();
    chips.dedup();
    assert_eq!(chips.len(), 1, "only the image's chip previews: {chips:?}");
    d.cx.simulate_mouse_move(chips[0].center(), None, Modifiers::none());
    d.settle();
    assert!(chat_widgets::md::peekable_chips().1, "hovering it shows the picture");
    d.cx.simulate_mouse_move(chips[0].center() + gpui::point(px(0.), px(60.)), None, Modifiers::none());
    d.settle();
    assert!(!chat_widgets::md::peekable_chips().1, "moving off puts it away");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Code in file and diff panes can be selected like text: a drag runs across
/// lines, a double click takes a word, and ⌘ C copies what's selected.
#[gpui::test]
fn selects_text_in_code_panes(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let util = project.join("src/util.rs");
    let opened = util.clone();
    d.act(move |s, cx| s.open(TabKind::File(opened), cx));
    d.wait("util.rs", 10, |d| d.read(|s| matches!(s.files.get(&util), Some(Ok(_)))));
    // A file's selection is its editor's; a diff's is the pane's own.
    let selected = |d: &mut Driver| {
        let ws = d.ws.clone();
        d.cx.update(|_, cx| {
            let s = ws.read(cx);
            match &s.tabs[s.active].kind {
                TabKind::File(path) => s.edits.get(path).map(|e| e.input.read(cx)).and_then(|input| {
                    let range = input.selected_range();
                    (!range.is_empty()).then(|| input.value()[range].to_string())
                }),
                _ => s.code_text_selected(),
            }
        })
    };

    // From `fn` on row 1 to just before `* 2` on row 2.
    let (from, to) = (d.point(1, 4), d.point(2, 6));
    d.cx.simulate_mouse_move(from, None, Modifiers::none());
    d.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(selected(&mut d).as_deref(), Some("fn twice(x: i32) -> i32 {\n    x "));
    d.keys("cmd-c");
    assert_eq!(d.cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("fn twice(x: i32) -> i32 {\n    x "));

    // A double click takes the word.
    let at = d.point(1, 9);
    d.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    d.cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count: 2, first_mouse: false });
    d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(selected(&mut d).as_deref(), Some("twice"));
    // Escape lets go a step at a time: the word the press picked, then the selection.
    d.keys("escape");
    assert_eq!(d.picked(), None);
    d.keys("escape");
    assert_eq!(selected(&mut d), None);

    // In a diff, only the drawn text is taken: no `+`, no hunk header.
    let main_rs = project.join("src/main.rs");
    d.act(|s, cx| s.open(TabKind::GitDiff(main_rs.clone(), false), cx));
    let diff = LineSource::GitDiff(main_rs.clone(), false);
    d.wait("the Git diff", 30, |d| d.read(|s| s.diff_sides(&diff).is_some()));
    assert_eq!(selected(&mut d), None, "a selection in another pane doesn't follow");
    let added = d.diff_row(&diff, LineKind::Add, "again");
    let at = d.point(added, 30);
    d.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    d.cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count: 3, first_mouse: false });
    d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(selected(&mut d).as_deref(), Some("\tlet again = util::twice(total);"));
}

/// A long diff draws only the rows in view, wherever it's scrolled to, and
/// gets its colours without anyone waiting on them.
#[gpui::test]
fn long_diffs_draw_only_what_shows(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let long = project.join("src/long.rs");
    std::fs::write(&long, (0..3000).map(|n| format!("pub fn f{n}() -> usize {{ {n} }}\n")).collect::<String>()).unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    let diff = LineSource::GitDiff(long.clone(), false);
    let opened = long.clone();
    d.wait("the new file in Git's status", 30, |d| {
        let opened = opened.clone();
        d.act(move |s, cx| s.open(TabKind::GitDiff(opened, false), cx));
        d.read(|s| s.diff_sides(&diff).is_some())
    });
    d.wait("the diff's colours", 30, |d| d.read(|s| s.diff_coloured(&diff)));
    assert_eq!(d.read(|s| s.diff_rows(&diff).map(|rows| (rows.lines.len(), rows.adds, rows.dels))), Some((3001, 3000, 0)));
    let drawn = |d: &mut Driver, row: usize| d.cx.debug_bounds(Box::leak(format!("code:{row}").into_boxed_str())).is_some();
    assert!(drawn(&mut d, 1) && !drawn(&mut d, 1500) && !drawn(&mut d, 3000), "only the top shows at first");

    // Scrolled to the end, the last rows are the ones drawn, where they belong.
    let at = d.point(5, 4);
    d.cx.simulate_mouse_move(at, None, Modifiers::none());
    d.cx.simulate_event(gpui::ScrollEvent { position: at, delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-1e6))), ..Default::default() });
    d.settle();
    // (Rows drawn on an earlier frame stay known to the test window, so only
    // rows never drawn can be told apart.)
    assert!(drawn(&mut d, 3000) && !drawn(&mut d, 1500), "the end shows once scrolled there");
    let last = d.cx.debug_bounds("code:3000").unwrap();
    let window = d.cx.update(|window, _| window.viewport_size());
    assert!(last.bottom() <= window.height && last.top() > px(0.), "the last row sits in the window: {last:?}");
    // And part of the way back, rows from the middle.
    d.cx.simulate_event(gpui::ScrollEvent { position: at, delta: gpui::ScrollDelta::Pixels(point(px(0.), px(30000.))), ..Default::default() });
    d.settle();
    assert!((1400..1700).any(|row| drawn(&mut d, row)) && !drawn(&mut d, 700) && !drawn(&mut d, 2300), "the middle shows, and nothing far from it");
}

/// A change tab follows its file when the whole change is staged, and back
/// when it is unstaged, rather than going stale on the side it left.
#[gpui::test]
fn change_tabs_follow_staging(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let main_rs = project.join("src/main.rs");
    let mut d = boot(cx, &config);
    d.settle();
    let opened = main_rs.clone();
    d.wait("the unstaged change", 30, |d| {
        let opened = opened.clone();
        d.act(move |s, cx| s.open(TabKind::GitDiff(opened, false), cx));
        d.read(|s| s.diff_sides(&LineSource::GitDiff(main_rs.clone(), false)).is_some())
    });
    let tabs = d.read(|s| s.tabs.len());

    for staged in [true, false] {
        if staged {
            sh(&project, &["git", "add", "src/main.rs"]);
        } else {
            sh(&project, &["git", "reset", "-q", "src/main.rs"]);
        }
        d.act(|s, cx| {
            s.git_diffs.clear();
            s.refresh_git(cx);
        });
        let side = TabKind::GitDiff(main_rs.clone(), staged);
        d.wait("the tab to follow the change", 30, |d| d.active() == side);
        assert_eq!(d.read(|s| s.tabs.len()), tabs, "the same tab, not another");
        let source = LineSource::GitDiff(main_rs.clone(), staged);
        d.wait("the diff on its new side", 30, |d| d.read(|s| s.diff_sides(&source).is_some()));
        assert_eq!(d.read(|s| s.stale(&side)), None);
    }
}

/// The push button turns to what the branch needs, and a pull that stops on
/// a conflict is settled from the Changes page: a side picked for it, the
/// file marked resolved, the merge continued, and the result pushed.
#[gpui::test]
fn syncs_and_settles_conflicts(cx: &mut TestAppContext) {
    use crate::git::{ConflictPiece, Diff, InProgress, Operation, Take};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let base = project.parent().unwrap().to_path_buf();
    let git = |dir: &Path, args: &[&str]| {
        let mut all = vec!["git", "-c", "user.name=t", "-c", "user.email=t@t"];
        all.extend(args);
        sh(dir, &all)
    };
    // A remote the project pushed to, which someone else has since pushed a
    // change to the line the project changes too.
    let (remote, other) = (base.join("remote.git"), base.join("other"));
    git(&base, &["init", "-q", "--bare", "remote.git"]);
    git(&project, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&project, &["config", "pull.rebase", "false"]);
    git(&project, &["push", "-q", "-u", "origin", "HEAD"]);
    git(&base, &["clone", "-q", remote.to_str().unwrap(), "other"]);
    std::fs::write(other.join("src/util.rs"), UTIL.replace("x * 2", "x + x")).unwrap();
    git(&other, &["commit", "-qam", "theirs"]);
    git(&other, &["push", "-q"]);
    let util = project.join("src/util.rs");
    std::fs::write(&util, UTIL.replace("x * 2", "2 * x")).unwrap();
    git(&project, &["commit", "-qm", "mine", "src/util.rs"]);

    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.side_open = true;
        s.side = super::Side::Changes;
        s.window_active = true;
        s.refresh_git(cx);
    });
    let press = |d: &mut Driver, what: &'static str| {
        let at = d.cx.debug_bounds(what).unwrap_or_else(|| panic!("{what} is drawn")).center();
        d.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        d.settle();
    };
    let git_is = |d: &mut Driver, f: &dyn Fn(&crate::git::Snapshot) -> bool| d.read(|s| !s.git_busy && s.git_snapshot().is_some_and(f));
    // Nobody asked for a fetch: the button learns of their commit by itself, and offers to sync.
    d.wait("a fetch to find their commit", 30, |d| git_is(d, &|g| (g.ahead, g.behind) == (1, 1)));
    press(&mut d, "git-sync");
    d.wait("the pull to stop on the conflict", 30, |d| git_is(d, &|g| g.state == Some(InProgress::Merge) && g.conflicts() == 1));
    assert!(d.read(|s| s.toast.is_some() && s.side == super::Side::Changes));

    // The conflicted file opens as its conflicts, each with both sides.
    let opened = util.clone();
    d.act(move |s, cx| s.open(TabKind::GitDiff(opened, false), cx));
    let key = (util.clone(), false);
    d.wait("the conflict", 30, |d| d.read(|s| matches!(s.git_diffs.get(&key), Some(Ok(Diff::Conflict { text: Some(_) })))));
    let block = d.read(|s| {
        let Some(Ok(Diff::Conflict { text: Some(text) })) = s.git_diffs.get(&key) else { unreachable!() };
        crate::git::conflict_pieces(text).into_iter().find_map(|p| if let ConflictPiece::Block(b) = p { Some(b) } else { None }).unwrap()
    });
    assert_eq!((block.current.trim(), block.incoming.trim()), ("2 * x", "x + x"));
    let file = util.clone();
    d.act(move |s, cx| s.settle_conflict(file, 0, block, Take::Incoming, cx));
    // Git checks it out with Windows' line ends where it's set to, and settling keeps them.
    d.wait("their side to be written", 30, |_| std::fs::read_to_string(&util).unwrap().replace("\r\n", "\n") == UTIL.replace("x * 2", "x + x"));
    d.wait("the view to follow", 30, |d| d.read(|s| matches!(s.git_diffs.get(&key), Some(Ok(Diff::Conflict { text: Some(t) })) if !t.contains("<<<<<<<"))));
    d.wait("git to be free", 30, |d| git_is(d, &|_| true));
    let file = util.clone();
    d.act(move |s, cx| s.settle_file(&file, None, cx));
    d.wait("the file to be resolved", 30, |d| git_is(d, &|g| g.conflicts() == 0 && g.state == Some(InProgress::Merge)));
    d.act(|s, cx| s.git_operation(Operation::Continue(InProgress::Merge), cx));
    d.wait("the merge to finish", 30, |d| git_is(d, &|g| g.state.is_none() && (g.ahead, g.behind) == (2, 0)));
    // With nothing left to pull, the same button pushes. The toast floats over it until it goes.
    d.act(|s, cx| s.dismiss_toast(cx));
    press(&mut d, "git-sync");
    d.wait("the push", 30, |d| git_is(d, &|g| (g.ahead, g.behind) == (0, 0)));
    assert!(d.read(|s| s.git_errors.len() == 1), "only the stopped pull left output behind");
    let _ = std::fs::remove_dir_all(base);
}

/// The agent's questions show as a card: a choice is picked, the "Other" box
/// takes typing, and Submit sends both back, after which the card shows them.
#[gpui::test]
fn answers_the_agents_questions(cx: &mut TestAppContext) {
    use crate::model::{AskOutcome, Block};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("ask me a question", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    let ask = |s: &Workspace| {
        s.current_thread()?.blocks.iter().find_map(|b| match b {
            Block::Ask(a) => Some((a.id, a.outcome.is_some())),
            _ => None,
        })
    };
    d.wait("the question", 30, |d| d.read(|s| ask(s).is_some()));
    let (id, _) = d.read(|s| ask(s).unwrap());
    // The card drew, and with it the input for the "Other" box.
    let other = d.read(|s| s.ask_inputs.iter().find(|((_, a, f), _)| *a == id && f == "question_0_custom").map(|(_, i)| i.clone()));
    let other = other.expect("the free-text answer gets an input");
    d.act(|s, cx| s.pick(s.current_thread().unwrap().id, id, "question_0".into(), "Redis".into(), cx));
    d.cx.update(|window, cx| other.update(cx, |i, cx| i.set_value("for caching", window, cx)));
    d.act(|s, cx| s.reply(s.current_thread().unwrap().id, id, false, cx));
    let shown = d.read(|s| {
        s.current_thread().unwrap().blocks.iter().find_map(|b| match b {
            Block::Ask(a) => match &a.outcome {
                Some(AskOutcome::Answered(answers)) => Some(answers.clone()),
                _ => None,
            },
            _ => None,
        })
    });
    assert_eq!(shown, Some(vec![("Database".into(), "Redis".into()), ("Other".into(), "for caching".into())]));
    assert!(d.read(|s| s.ask_inputs.is_empty()), "a settled card lets go of its inputs");
    let said = |s: &Workspace| s.current_thread().unwrap().blocks.iter().any(|b| matches!(b, Block::Text(t) if t.contains(r#""question_0": "Redis""#) && t.contains("for caching")));
    d.wait("the agent to read the answers", 30, |d| d.read(said));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The question card answers from the keyboard: it takes the keys when it
/// shows, arrows and Space choose, Tab moves into the "Other" box (where Space
/// types), and ⌘ Enter sends it all and hands the keys back to the composer.
#[gpui::test]
fn answers_the_agents_questions_from_the_keyboard(cx: &mut TestAppContext) {
    use crate::model::{AskOutcome, Block};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("ask me a question", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    d.wait("the question", 30, |d| d.read(|s| s.waiting_ask().is_some()));
    d.settle();
    let card_focused = |d: &mut Driver| d.cx.update(|window, cx| ws.read(cx).ask_focus.is_focused(window));
    assert!(card_focused(&mut d), "a question takes the keys when it shows");
    assert_eq!(d.read(|s| s.ask_position().map(|(_, _, q, c)| (q, c))), Some((0, 0)));

    d.keys("down");
    assert_eq!(d.read(|s| s.ask_position().map(|(_, _, q, c)| (q, c))), Some((0, 1)));
    d.keys("space");
    let picks = d.read(|s| s.waiting_ask().unwrap().1.picks.get("question_0").cloned());
    assert_eq!(picks, Some(vec!["Redis".to_string()]));

    d.keys("tab");
    d.keys("f o r space c a c h i n g");
    let typed = d.read(|s| s.ask_inputs.iter().find(|((_, _, f), _)| f == "question_0_custom").map(|(_, i)| i.clone()));
    let typed = d.cx.update(|_, cx| typed.unwrap().read(cx).value().to_string());
    assert_eq!(typed, "for caching");

    d.keys("cmd-enter");
    let shown = d.read(|s| {
        s.current_thread().unwrap().blocks.iter().find_map(|b| match b {
            Block::Ask(a) => match &a.outcome {
                Some(AskOutcome::Answered(answers)) => Some(answers.clone()),
                _ => None,
            },
            _ => None,
        })
    });
    assert_eq!(shown, Some(vec![("Database".into(), "Redis".into()), ("Other".into(), "for caching".into())]));
    let composer_focused = d.cx.update(|window, cx| gpui::Focusable::focus_handle(ws.read(cx).composer.read(cx), cx).is_focused(window));
    assert!(composer_focused, "the composer gets the keys back");

    // Escape skips, without also stopping the agent.
    d.wait("the first turn to end", 30, |d| d.read(|s| !s.current_thread().unwrap().state.busy()));
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("another question", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    d.wait("the second question", 30, |d| d.read(|s| s.waiting_ask().is_some()));
    d.settle();
    d.keys("escape");
    let said = |s: &Workspace| s.current_thread().unwrap().blocks.iter().any(|b| matches!(b, Block::Text(t) if t.contains("decline")));
    d.wait("the agent to hear it was skipped", 30, |d| d.read(said));
    let stopped = d.read(|s| s.current_thread().unwrap().blocks.iter().any(|b| matches!(b, Block::Notice(n) if n == "Stopped")));
    assert!(!stopped, "skipping isn't stopping");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ F finds text in the thread showing, even from the composer: matches are
/// counted, ↵ and ⇧ ↵ step through them (wrapping), and esc puts the bar away.
/// Text picked in the transcript is commented on in a box where it was
/// picked: an empty box goes on a click elsewhere, a written one stays, and
/// ↵ puts the comment in the draft as a chip. The part stays marked, and
/// still is once the message has gone.
#[gpui::test]
fn comments_on_the_transcript(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.start_thread(cx);
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message { text: "Make him look".into(), at: None, from: Default::default() }));
        thread.blocks.push(Block::Text("Stuart turns to the message on its usual spring.".into()));
    });
    d.settle();
    // Where words are, found with the find bar.
    let composer = d.read(|s| s.composer.clone());
    d.cx.update(|window, cx| composer.update(cx, |c, cx| c.focus(window, cx)));
    let mut at = |d: &mut Driver, word: &str| {
        d.keys("cmd-f");
        d.keys("cmd-a backspace");
        d.keys(&word.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" "));
        let found = d.read(|s| {
            let selection = s.selection.borrow();
            let current = selection.find.as_ref().and_then(|f| f.current).unwrap();
            let (at, line) = selection.position(current).unwrap();
            at + point(px(1.), line / 2.)
        });
        d.keys("escape");
        found
    };
    let (from, to) = (at(&mut d, "turns"), at(&mut d, "spring"));
    let pick = |d: &mut Driver| {
        d.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        d.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        d.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        d.settle();
        assert!(d.read(|s| s.selection.borrow().text().is_some_and(|t| t.starts_with("turns"))), "text is picked");
    };
    let marks = |d: &mut Driver| d.read(|s| s.selection.borrow().quotes.iter().map(|q| q.flag).collect::<Vec<_>>());

    pick(&mut d);
    d.keys("cmd-l");
    d.settle();
    assert!(d.cx.debug_bounds("comment-box").is_some(), "the box opens");
    assert_eq!(marks(&mut d), [false], "what's commented on stays lit, unflagged, while it's written");
    // Empty, a click elsewhere lets it go.
    let elsewhere = d.cx.debug_bounds("chat").unwrap().origin + point(px(30.), px(10.));
    d.cx.simulate_click(elsewhere, Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.comment.is_none()), "an empty box goes on a click away");
    assert!(marks(&mut d).is_empty());

    pick(&mut d);
    d.keys("cmd-l");
    d.settle();
    d.cx.simulate_input("Faster");
    d.cx.simulate_click(elsewhere, Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.comment.is_some()), "a written box stays");
    // Back in it, ↵ adds it.
    let field = d.cx.debug_bounds("comment-box").expect("still drawn");
    d.cx.simulate_click(field.center(), Modifiers::none());
    d.keys("enter");
    d.settle();
    assert!(d.read(|s| s.comment.is_none()), "↵ adds it");
    let chips = d.cx.update(|_, cx| composer.read(cx).chips().to_vec());
    assert_eq!(chips.len(), 1);
    assert!(chips[0].label.contains("turns"), "the chip shows what was picked: {}", chips[0].label);
    let comment = super::mentions::Comment::from_reference(&chips[0].reference).unwrap();
    assert_eq!(comment.text, "Faster");
    assert_eq!(marks(&mut d), [true], "marked, with its flag");

    // Sent: the draft goes, and the message's chip keeps it marked.
    let shown = d.cx.update(|_, cx| super::composer_view::replace_file_mentions(&composer.read(cx).content(), super::composer_view::Mentions::Chips));
    d.act(move |s, cx| {
        s.current_thread_mut().unwrap().blocks.push(Block::User(Message { text: shown.clone().into(), at: None, from: Default::default() }));
        s.quote_marks.clear();
        s.composer.update(cx, |c, cx| c.set_content(Default::default(), cx));
    });
    d.settle();
    assert_eq!(marks(&mut d), [true], "still marked once sent");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn finds_text_in_the_thread(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.start_thread(cx);
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message { text: "Where is the Needle?".into(), at: None, from: Default::default() }));
        for n in 0..40 {
            thread.blocks.push(Block::Text(format!("Paragraph {n} says nothing much.")));
        }
        thread.blocks.push(Block::Text("Found a needle, and **another needle**.".into()));
    });
    // A new thread shows its end; start from the top, where the first match is.
    d.act(|s, _| {
        s.follow = false;
        s.transcript.set_offset(point(px(0.), px(0.)));
    });
    let composer = d.read(|s| s.composer.clone());
    d.cx.update(|window, cx| composer.update(cx, |c, cx| c.focus(window, cx)));
    d.keys("cmd-f");
    assert!(d.read(|s| s.thread_find_open), "⌘ F opens the bar, over the composer too");
    d.keys("n e e d l e");
    let count = |d: &mut Driver| d.read(|s| s.thread_find_count());
    assert_eq!(count(&mut d), Some((Some(0), 3)), "the first match in view is current");
    d.keys("enter");
    assert_eq!(count(&mut d), Some((Some(1), 3)));
    // The match far down was scrolled to.
    let shown = d.read(|s| {
        let selection = s.selection.borrow();
        let current = selection.find.as_ref().and_then(|f| f.current).unwrap();
        let (at, _) = selection.position(current).unwrap();
        let view = s.transcript.bounds();
        at.y >= view.top() && at.y <= view.bottom()
    });
    assert!(shown, "the current match scrolls into view");
    d.keys("enter enter");
    assert_eq!(count(&mut d), Some((Some(0), 3)), "stepping wraps around");
    d.keys("shift-enter");
    assert_eq!(count(&mut d), Some((Some(2), 3)));
    d.keys("escape");
    assert!(d.read(|s| !s.thread_find_open && s.selection.borrow().find.is_none()));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A long thread lays out only the rows in view: it opens at its end and
/// stays there as output streams in; scrolled back, it holds its place as more
/// comes; and find reaches a match far out of view, scrolling it in.
#[gpui::test]
fn a_long_thread_lays_out_only_what_is_in_view(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let blocks = 1200;
    d.act(|s, cx| {
        s.start_thread(cx);
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message { text: "Tell me everything".into(), at: None, from: Default::default() }));
        for n in 1..blocks {
            let line = if n == 7 { "The lighthouse keeper woke.".to_string() } else { format!("Paragraph {n} says nothing much.") };
            thread.blocks.push(Block::Text(line));
        }
    });
    d.settle();
    let laid_out = |d: &mut Driver, block: usize| d.read(|s| s.selection.borrow().laid_out(block));
    let drawn = |d: &mut Driver| d.read(|s| (0..s.current_thread().unwrap().blocks.len()).filter(|b| s.selection.borrow().laid_out(*b)).count());
    assert!(laid_out(&mut d, blocks - 1), "it opens at its end");
    assert!(!laid_out(&mut d, 0), "the start isn't laid out");
    assert!(drawn(&mut d) < 100, "only what's in view is laid out, not {}", drawn(&mut d));

    // Pinned to the end, new output stays in view.
    d.act(|s, cx| {
        s.current_thread_mut().unwrap().blocks.push(Block::Text("And one more thing.".into()));
        cx.notify();
    });
    d.settle();
    assert!(laid_out(&mut d, blocks), "the end is followed");

    // Scrolled back to the start, more output doesn't move the view.
    d.act(|s, cx| {
        s.follow = false;
        s.transcript.set_offset(point(px(0.), px(0.)));
        cx.notify();
    });
    d.settle();
    assert!(laid_out(&mut d, 0) && !laid_out(&mut d, blocks), "the start is in view");
    let at = d.read(|s| s.transcript.offset().y);
    d.act(|s, cx| {
        s.current_thread_mut().unwrap().blocks.push(Block::Text("Still going.".into()));
        cx.notify();
    });
    d.settle();
    assert_eq!(d.read(|s| s.transcript.offset().y), at, "the view holds its place");
    assert!(laid_out(&mut d, 0));

    // Find counts matches never laid out, and steps to them.
    d.act(|s, cx| {
        s.current_thread_mut().unwrap().blocks.push(Block::Text("A lighthouse at the very end.".into()));
        cx.notify();
    });
    d.settle();
    let composer = d.read(|s| s.composer.clone());
    d.cx.update(|window, cx| composer.update(cx, |c, cx| c.focus(window, cx)));
    d.keys("cmd-f");
    d.keys("l i g h t h o u s e");
    d.settle();
    let count = |d: &mut Driver| d.read(|s| s.thread_find_count());
    assert_eq!(count(&mut d), Some((Some(0), 2)), "both matches, the one in view current");
    d.keys("enter");
    d.settle();
    assert_eq!(count(&mut d), Some((Some(1), 2)));
    let last = d.read(|s| s.current_thread().unwrap().blocks.len() - 1);
    assert!(laid_out(&mut d, last), "the far match is scrolled in");
    let shown = d.read(|s| {
        let selection = s.selection.borrow();
        let current = selection.find.as_ref().and_then(|f| f.current).unwrap();
        let (at, _) = selection.position(current).unwrap();
        let view = s.transcript.bounds();
        current.0.0 == last && at.y >= view.top() && at.y <= view.bottom()
    });
    assert!(shown, "and lit in view");
    d.keys("enter");
    d.settle();
    assert_eq!(count(&mut d), Some((Some(0), 2)), "wrapping back to the start");
    assert!(laid_out(&mut d, 7));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Switching threads and back finds each where it was left: one scrolled
/// back holds its place, one at its end still follows it.
#[gpui::test]
fn threads_keep_their_scroll_place(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let fill = |s: &mut Workspace, title: &str| {
        let thread = s.current_thread_mut().unwrap();
        thread.title = title.to_string().into();
        thread.blocks.push(Block::User(Message { text: "Tell me everything".into(), at: None, from: Default::default() }));
        for n in 1..300 {
            thread.blocks.push(Block::Text(format!("Paragraph {n} says nothing much.")));
        }
    };
    d.act(|s, cx| {
        s.start_thread(cx);
        fill(s, "first");
    });
    d.settle();
    d.act(|s, cx| {
        s.start_thread(cx);
        fill(s, "second");
    });
    d.settle();
    let index = |d: &mut Driver, title: &str| {
        let title = title.to_string();
        d.read(move |s| s.current_project().threads.iter().position(|t| t.title.as_ref() == title).unwrap())
    };
    let laid_out = |d: &mut Driver, block: usize| d.read(|s| s.selection.borrow().laid_out(block));
    let (first, second) = (index(&mut d, "first"), index(&mut d, "second"));

    // The first, scrolled back a way.
    d.act(|s, cx| s.select_thread(first, cx));
    d.settle();
    d.act(|s, cx| {
        s.follow = false;
        s.transcript.0.scroll_to(gpui::ListOffset { item_ix: 100, offset_in_item: px(0.) });
        cx.notify();
    });
    d.settle();
    let top = d.read(|s| s.transcript.0.logical_scroll_top().item_ix);
    assert!(top == 100 && laid_out(&mut d, 100) && !laid_out(&mut d, 299), "scrolled back from the end");

    // Away and back: the same place, not the end.
    d.act(|s, cx| s.select_thread(second, cx));
    d.settle();
    assert!(laid_out(&mut d, 299) && d.read(|s| s.follow), "the other opens at its end");
    d.act(|s, cx| s.select_thread(first, cx));
    d.settle();
    assert_eq!(d.read(|s| s.transcript.0.logical_scroll_top().item_ix), top, "back where it was left");
    assert!(!d.read(|s| s.follow) && !laid_out(&mut d, 299));

    // The second was left at its end, so it still follows it.
    d.act(|s, cx| s.select_thread(second, cx));
    d.settle();
    assert!(d.read(|s| s.follow) && laid_out(&mut d, 299));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A restart opens a project's tabs again, in their order, pinned as they
/// were, on the chat whichever was showing; those that can't come back are left out.
#[gpui::test]
fn tabs_come_back_after_a_restart(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let (main, util, gone) = (project.join("src/main.rs"), project.join("src/util.rs"), project.join("gone.txt"));
    std::fs::write(&gone, "soon gone\n").unwrap();
    let kinds = |d: &mut Driver| d.read(|s| s.tabs.iter().map(|t| (t.kind.clone(), t.pinned)).collect::<Vec<_>>());
    let before = {
        let mut d = boot(cx, &config);
        d.settle();
        let (main, util, gone) = (main.clone(), util.clone(), gone.clone());
        d.act(move |s, cx| {
            s.open(TabKind::File(main), cx);
            s.open(TabKind::File(gone), cx);
            s.open(TabKind::File(util.clone()), cx);
            let at = s.tabs.iter().position(|t| t.kind == TabKind::File(util.clone())).unwrap();
            s.tabs[at].pinned = true;
            let main_at = s.tabs.iter().position(|t| matches!(&t.kind, TabKind::File(p) if p.ends_with("main.rs"))).unwrap();
            s.active = main_at;
            cx.notify();
        });
        d.settle();
        d.act(|s, _| {
            let _ = s.settings.save();
        });
        kinds(&mut d)
    };
    std::fs::remove_file(&gone).unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    let expected: Vec<_> = before.into_iter().filter(|(k, _)| *k != TabKind::File(gone.clone())).collect();
    assert_eq!(kinds(&mut d), expected, "the same tabs, in order, without the one whose file is gone");
    assert_eq!(d.active(), TabKind::Chat, "on the chat, not the tab that was showing");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// After a restart, only the thread on show has its blocks read in; another
/// is read when opened, and let go of again once put away and saved.
#[gpui::test]
fn threads_load_when_opened(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    {
        let mut d = boot(cx, &config);
        d.settle();
        for (n, at) in [("older", 1_000), ("newer", 2_000)] {
            d.act(|s, cx| {
                s.next_thread += 1;
                let mut t = crate::model::Thread::new(s.next_thread, 0);
                t.title = n.into();
                t.blocks.push(Block::User(Message { text: format!("the {n} one").into(), at: Some(at), from: Default::default() }));
                t.mark_active(at);
                s.projects[s.project].threads.push(t);
                let _ = cx;
            });
        }
        d.act(|s, _| s.save_now());
    }
    let mut d = boot(cx, &config);
    d.settle();
    let loaded = |d: &mut Driver| d.read(|s| s.current_project().threads.iter().map(|t| (t.title.to_string(), !t.unloaded)).collect::<Vec<_>>());
    let state = loaded(&mut d);
    assert!(state.contains(&("newer".into(), true)) && state.contains(&("older".into(), false)), "only the one on show: {state:?}");
    let older = d.read(|s| s.current_project().threads.iter().position(|t| t.title.as_ref() == "older").unwrap());
    d.act(|s, cx| s.select_thread(older, cx));
    assert!(d.read(|s| matches!(s.current_thread().unwrap().blocks.first(), Some(Block::User(m)) if m.text.as_ref() == "the older one")));
    // Back to the other; the one put away has no agent running, so the next
    // save lets go of it.
    let newer = d.read(|s| s.current_project().threads.iter().position(|t| t.title.as_ref() == "newer").unwrap());
    d.act(|s, cx| {
        s.select_thread(newer, cx);
        for t in &mut s.projects[s.project].threads {
            t.session = None;
        }
        s.save_now();
    });
    assert!(loaded(&mut d).contains(&("older".into(), false)), "put away and saved: let go of");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A restart opens on the project and thread that were on show, not the
/// first project's latest thread.
#[gpui::test]
fn restart_resumes_the_last_project_and_thread(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    {
        let mut d = boot(cx, &config);
        d.settle();
        for (n, at) in [("older", 1_000), ("newer", 2_000)] {
            d.act(|s, _| {
                s.next_thread += 1;
                let mut t = crate::model::Thread::new(s.next_thread, 0);
                t.title = n.into();
                t.blocks.push(Block::User(Message { text: format!("the {n} one").into(), at: Some(at), from: Default::default() }));
                t.mark_active(at);
                s.projects[s.project].threads.push(t);
            });
        }
        d.act(|s, cx| {
            s.save_now();
            let older = s.current_project().threads.iter().position(|t| t.title.as_ref() == "older").unwrap();
            s.select_thread(older, cx);
        });
    }
    let place = |d: &mut Driver| d.read(|s| (s.project, s.current_thread().map(|t| t.title.to_string())));
    {
        let mut d = boot(cx, &config);
        d.settle();
        let (at, title) = place(&mut d);
        assert_eq!(title.as_deref(), Some("older"), "the thread that was on show, not the latest");
        assert!(d.read(|s| s.current_project().path.is_some()) && at > 0);
        // Chats, on a thread never written to.
        d.act(|s, cx| s.select_project(0, cx));
    }
    let mut d = boot(cx, &config);
    d.settle();
    assert_eq!(place(&mut d).0, 0, "the project that was on show");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A search result picked from the thread list opens its thread at the
/// paragraph it came from, scrolled into view and lit for a moment.
#[gpui::test]
fn search_results_open_at_their_paragraph(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let block = 31;
    d.act(|s, cx| {
        s.start_thread(cx);
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message { text: "Tell me a story".into(), at: None, from: Default::default() }));
        for n in 0..30 {
            thread.blocks.push(Block::Text(format!("Paragraph {n} says nothing much.")));
        }
        thread.blocks.push(Block::Text("Once.\n\nThe lighthouse keeper woke.\n\nThe end.".into()));
        for n in 30..60 {
            thread.blocks.push(Block::Text(format!("Paragraph {n} says nothing much.")));
        }
    });
    let id = d.read(|s| s.current_thread().unwrap().id);
    // Looking at another thread when the result is picked.
    d.act(|s, cx| s.start_thread(cx));
    let search = d.read(|s| s.thread_search.clone());
    d.cx.update(|window, cx| search.update(cx, |i, cx| i.set_value("lighthouse", window, cx)));
    d.settle();
    let index = d.read(|s| s.current_project().threads.iter().position(|t| t.id == id).unwrap());
    d.act(|s, cx| s.reveal_hit(index, block, 0, cx));
    d.settle();
    let (lit, shown) = d.read(|s| {
        let selection = s.selection.borrow();
        let flash = selection.flash.as_ref().map(|f| f.key);
        let view = s.transcript.bounds();
        let shown = flash.and_then(|k| selection.bounds(k)).is_some_and(|b| b.top() >= view.top() && b.bottom() <= view.bottom());
        (flash, shown)
    });
    assert_eq!(d.read(|s| s.thread), index, "the result's thread opens");
    assert_eq!(lit.map(|k| k.0), Some(block), "the paragraph's block is lit");
    assert!(shown, "and scrolled into view");
    let text = d.read(|s| s.selection.borrow().flash.as_ref().map(|f| f.needle.clone()));
    assert_eq!(text.as_deref(), Some("lighthouse"));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ ⇧ O finds files by name on the Files page: ↓ picks the next, ↵ opens
/// the pick, and esc goes back to the tree.
#[gpui::test]
fn finds_files_by_name(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.keys("cmd-shift-o");
    assert!(d.read(|s| s.file_find_open && s.side_open && s.side == super::Side::Files));
    d.keys("u t i l");
    d.wait("the file index", 10, |d| d.read(|s| !s.mention_indexing && s.mention_index.is_some()));
    let ws = d.ws.clone();
    let found = |d: &mut Driver| d.cx.update(|_, cx| ws.read(cx).found_files(cx).iter().map(|c| c.path.clone()).collect::<Vec<_>>());
    let names = found(&mut d);
    assert_eq!(names.first(), Some(&project.join("src/util.rs")), "the name match comes first: {names:?}");
    // Letters in order, not together: "smn" finds src/main.rs.
    let input = d.read(|s| s.file_find.clone());
    d.cx.update(|window, cx| input.update(cx, |i, cx| i.set_value("smn", window, cx)));
    d.settle();
    let names = found(&mut d);
    assert!(names.contains(&project.join("src/main.rs")), "{names:?}");
    d.keys("down up enter");
    assert_eq!(d.active(), TabKind::File(names[0].clone()));
    d.cx.update(|window, cx| input.update(cx, |i, cx| i.focus(window, cx)));
    d.keys("escape");
    assert!(d.read(|s| !s.file_find_open));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Put `text` in `input` as if typed: since GPUI Kit 1.0 `set_value` tells
/// no one, and what's typed does.
fn typed(input: &mut gpui_component::input::InputState, text: &str, window: &mut gpui::Window, cx: &mut gpui::Context<gpui_component::input::InputState>) {
    input.set_value(text.to_string(), window, cx);
    cx.emit(gpui_component::input::InputEvent::Change);
}

/// ⌘ ⇧ F opens the project's Search tab: matches show grouped by file as
/// typed, whole words narrow them, ↓ ↵ opens the picked match, and Replace
/// all rewrites every file that matched.
#[gpui::test]
fn searches_the_project_in_a_tab(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.keys("cmd-shift-f");
    assert_eq!(d.active(), TabKind::Search);
    let id = d.read(|s| s.current_project().id);
    let query = d.read(move |s| s.searches[&id].query.clone());
    let found = move |d: &mut Driver| {
        d.read(move |s| s.searches[&id].results.iter().map(|f| (f.path.strip_prefix(&s.current_project().roots()[0]).unwrap().to_string_lossy().replace('\\', "/"), f.count)).collect::<Vec<_>>())
    };
    d.cx.update(|window, cx| query.update(cx, |i, cx| typed(i, "twice", window, cx)));
    d.wait("the search", 10, move |d| {
        d.cx.executor().advance_clock(Duration::from_millis(200));
        d.settle();
        d.read(move |s| s.searches[&id].summary.is_some() && s.searches[&id].searched.as_ref().is_some_and(|q| q.text == "twice"))
    });
    assert_eq!(found(&mut d), vec![("src/main.rs".to_string(), 2), ("src/util.rs".to_string(), 1)]);
    // Whole words: "twic" is part of a word only.
    d.cx.update(|window, cx| query.update(cx, |i, cx| typed(i, "twic", window, cx)));
    d.wait("the search", 10, move |d| {
        d.cx.executor().advance_clock(Duration::from_millis(200));
        d.settle();
        d.read(move |s| s.searches[&id].summary.is_some() && s.searches[&id].searched.as_ref().is_some_and(|q| q.text == "twic"))
    });
    assert_eq!(found(&mut d).len(), 2);
    d.cx.update(|window, cx| query.update(cx, |i, cx| i.focus(window, cx)));
    d.keys("alt-cmd-w");
    d.wait("the search", 10, move |d| {
        d.cx.executor().advance_clock(Duration::from_millis(200));
        d.settle();
        d.read(move |s| s.searches[&id].summary.is_some() && s.searches[&id].searched.as_ref().is_some_and(|q| q.whole_word))
    });
    assert!(found(&mut d).is_empty());
    d.keys("alt-cmd-w");
    d.cx.update(|window, cx| query.update(cx, |i, cx| typed(i, "twice", window, cx)));
    d.wait("the search", 10, move |d| {
        d.cx.executor().advance_clock(Duration::from_millis(200));
        d.settle();
        d.read(move |s| s.searches[&id].summary.is_some() && s.searches[&id].searched.as_ref().is_some_and(|q| q.text == "twice" && !q.whole_word))
    });
    // The first match is picked; ↓ moves to the second, ↵ opens it.
    d.cx.update(|window, cx| query.update(cx, |i, cx| i.focus(window, cx)));
    d.keys("down enter");
    assert_eq!(d.active(), TabKind::File(project.join("src/main.rs")));
    // Replace all, from the Search tab.
    d.keys("cmd-shift-f");
    assert_eq!(d.active(), TabKind::Search);
    d.keys("alt-cmd-r");
    let replace = d.read(move |s| s.searches[&id].replace.clone());
    d.cx.update(|window, cx| replace.update(cx, |i, cx| typed(i, "thrice", window, cx)));
    d.keys("enter");
    d.wait("the search again", 10, move |d| {
        d.cx.executor().advance_clock(Duration::from_millis(200));
        d.settle();
        d.read(move |s| s.searches[&id].summary.is_some())
    });
    assert!(found(&mut d).is_empty());
    let util = std::fs::read_to_string(project.join("src/util.rs")).unwrap();
    assert!(util.contains("pub fn thrice(x: i32)"), "{util}");
    let main = std::fs::read_to_string(project.join("src/main.rs")).unwrap();
    assert_eq!(main.matches("util::thrice").count(), 2, "{main}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn opens_a_thread_from_the_project_hover_preview(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.act(|s, cx| s.select_project(0, cx));
    let thread = add_thread(&mut d, "Find me in the preview", vec![
        crate::model::Block::User(crate::model::Message::now("Earlier message")),
    ]);
    d.act(|s, cx| s.select_project(1, cx));
    let tile = d.cx.debug_bounds("rail-chats").expect("Chats plus button").center();
    d.cx.simulate_mouse_move(tile, None, Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.project), 1, "hover only previews");
    let selector = Box::leak(format!("rail-preview-thread:{thread}").into_boxed_str());
    let row = d.cx.debug_bounds(selector).expect("saved thread is in the preview").center();
    d.cx.simulate_mouse_move(row, None, Modifiers::none());
    d.cx.simulate_click(row, Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.current_thread().map(|t| t.id)), Some(thread));
    assert!(d.read(|s| s.rail_preview.is_none()));
    d.act(|s, cx| s.select_project(1, cx));
    d.cx.simulate_click(tile, Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.current_thread().map(|t| t.id)), Some(thread), "the plus still switches to Chats");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ , opens settings over the workspace with the search box taking the
/// keys; typing filters across sections, and esc closes the dialog even from
/// the search box.
#[gpui::test]
fn searches_and_closes_settings(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.keys("cmd-,");
    assert!(d.read(|s| s.prefs_open));
    assert!(d.cx.debug_bounds("preferences-dialog").is_some());
    assert!(d.cx.debug_bounds("close-settings").is_some());
    d.keys("cmd-,");
    assert_eq!(d.cx.windows().len(), 1);
    let search = d.read(|s| s.prefs_search.clone());
    let focused = d.cx.update(|window, cx| gpui::Focusable::focus_handle(search.read(cx), cx).is_focused(window));
    assert!(focused, "the search box takes the keys");
    // In one go: gpui keeps the bounds of rows drawn in earlier frames, so a
    // letter at a time would leave every row's behind.
    d.cx.update(|window, cx| search.update(cx, |i, cx| i.set_value("indent", window, cx)));
    d.settle();
    // The matching row drew, from another section; the others didn't.
    assert!(d.cx.debug_bounds("pref-row:Indent guides").is_some());
    assert!(d.cx.debug_bounds("pref-row:Tab width").is_none());
    d.keys("escape");
    assert!(d.read(|s| !s.prefs_open));
    d.keys("cmd-,");
    d.wait("Settings to settle", 2, |d| d.read(|s| s.prefs_motion.finished()));
    let close = d.cx.debug_bounds("close-settings").expect("the in-window close button");
    d.cx.simulate_click(close.center(), Modifiers::none());
    d.settle();
    assert!(d.read(|s| !s.prefs_open));
    assert_eq!(d.cx.windows().len(), 1);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn changes_color_theme_in_preferences(cx: &mut TestAppContext) {
    use crate::settings::ColorTheme;

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.keys("cmd-,");
    d.wait("Settings to settle", 2, |d| d.read(|s| s.prefs_motion.finished()));
    let picker = d.cx.debug_bounds("pref-dark-palette").expect("the appearance page has a dark theme picker");
    d.cx.simulate_click(picker.center(), Modifiers::none());
    d.settle();
    d.keys("g i t h u b");
    d.keys("enter");

    assert_eq!(d.read(|s| s.settings.appearance.theme_preset), ColorTheme::GitHubDark);
    assert_eq!(d.cx.update(|_, cx| crate::theme::palette(cx).background), 0x0d1117);
    let saved: crate::settings::Settings = serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved.appearance.theme_preset, ColorTheme::GitHubDark);
    for (control, dark) in [("pref-mode-light", false), ("pref-mode-dark", true)] {
        let button = d.cx.debug_bounds(control).expect("appearance mode button");
        d.cx.simulate_click(button.center(), Modifiers::none());
        d.settle();
        assert_eq!(d.cx.update(|_, cx| crate::theme::palette(cx).dark), dark);
        assert_eq!(d.read(|s| s.settings.appearance.theme_preset), ColorTheme::GitHubDark);
    }
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn theme_picker_shortcut_previews_cancels_and_saves(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let appearance = d.read(|s| s.settings.appearance);
    let background = d.cx.update(|_, cx| crate::theme::palette(cx).background);
    d.keys("cmd-k");
    assert!(d.read(|s| s.launcher.open));
    d.keys("cmd-t");
    assert!(d.cx.debug_bounds("theme-filter:All").is_some(), "the theme picker opened");
    let index = d.read(|s| s.launcher.selected);
    d.keys("down");
    assert_ne!(d.read(|s| s.launcher.selected), index, "Down moves the active theme");
    assert_ne!(d.cx.update(|_, cx| crate::theme::palette(cx).background), background);
    assert_eq!(d.read(|s| s.settings.appearance), appearance, "preview doesn't change saved preferences");
    d.keys("escape");
    assert_eq!(d.cx.update(|_, cx| crate::theme::palette(cx).background), background);
    d.keys("cmd-k cmd-t");
    d.keys("g i t h u b");
    d.keys("enter");
    assert!(!d.read(|s| s.launcher.open));
    assert_eq!(d.cx.update(|_, cx| crate::theme::palette(cx).background), 0x0d1117);
    assert_eq!(d.read(|s| s.settings.appearance.theme_preset), crate::settings::ColorTheme::GitHubDark);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn compact_context_starts_a_fresh_thread_and_keeps_the_source(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let original = add_thread(&mut d, "Investigate parser", vec![
        Block::User(Message::now("Find why the parser skips a line")),
        Block::Tool(crate::model::ToolCall {
            id: "read".into(), title: "Read".into(), kind: crate::agent::Kind::Read, status: crate::agent::Status::Done,
            diffs: vec![], output: "Verbose output that should not carry over".into(), locations: vec![], subagent: None,
        }),
        Block::Text("The bug is in the line iterator.".into()),
    ]);
    let ws = d.ws.clone();
    d.act(|s, cx| s.select_thread(0, cx));
    d.settle();
    d.cx.update(|window, cx| ws.update(cx, |s, cx| {
        s.composer.update(cx, |input, cx| input.set_value("Keep this draft", window, cx));
        s.continue_fresh(window, cx);
    }));
    d.settle();
    d.read(|s| {
        let fresh = s.current_thread().expect("fresh thread");
        assert_ne!(fresh.id, original);
        let Block::Handoff { brief, .. } = &fresh.blocks[0] else { panic!("expected a handoff brief") };
        assert!(brief.contains("Find why the parser skips a line"));
        assert!(brief.contains("The bug is in the line iterator."));
        assert!(!brief.contains("Verbose output"));
        assert_eq!(s.current_project().threads.iter().find(|t| t.id == original).unwrap().blocks.len(), 3);
        assert_eq!(s.drafts[&original].text, "Keep this draft");
    });
    assert_eq!(d.cx.update(|_, cx| ws.read(cx).composer.read(cx).value().to_string()), "Continue where you left off.");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A click on a Context panel section's heading folds its rows away, the
/// sections below rising into the room, and another brings them back. The
/// fold is kept in settings.
#[gpui::test]
fn context_sections_fold_from_their_headings(cx: &mut TestAppContext) {
    use crate::model::Block;

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let main = project.join("src/main.rs");
    add_thread(&mut d, "Read the parser", vec![
        Block::User(crate::model::Message::now("Look at main")),
        Block::Tool(crate::model::ToolCall {
            id: "read".into(), title: "Read main.rs".into(), kind: crate::agent::Kind::Read, status: crate::agent::Status::Done,
            diffs: vec![], output: "fn main() {}".into(), locations: vec![main], subagent: None,
        }),
    ]);
    d.act(|s, cx| {
        s.select_thread(0, cx);
        let thread = s.current_thread_mut().unwrap();
        thread.plan = ["Read", "Fix", "Test"].map(|step| (crate::agent::Step::Todo, step.to_owned())).into();
        s.side = super::Side::Context;
        s.side_open = true;
    });
    // Past the fold's animation, then a fresh frame where it's done.
    let after_fold = |d: &mut Driver| {
        std::thread::sleep(super::side::FOLD + Duration::from_millis(60));
        d.settle();
        d.cx.debug_bounds("section-files").expect("the Files heading").origin.y
    };
    let open = d.cx.debug_bounds("section-files").expect("the Files heading").origin.y;

    let plan = d.cx.debug_bounds("section-plan").expect("the Plan heading");
    d.cx.simulate_click(plan.center(), Modifiers::none());
    let folded = after_fold(&mut d);
    assert_eq!(open - folded, px(3. * 26.), "the plan's three rows fold away and Files rises");
    assert!(d.read(|s| s.settings.folded_sections.contains("plan")));
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["folded_sections"], serde_json::json!(["plan"]), "kept in settings");

    let plan = d.cx.debug_bounds("section-plan").expect("the Plan heading");
    d.cx.simulate_click(plan.center(), Modifiers::none());
    assert_eq!(after_fold(&mut d), open, "a second click brings the rows back");
    assert!(d.read(|s| s.settings.folded_sections.is_empty()));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn context_limit_offers_recovery_in_the_transcript(cx: &mut TestAppContext) {
    use crate::model::Block;

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let original = add_thread(&mut d, "Recover parser task", vec![
        Block::User(crate::model::Message::now("Fix the parser")),
        Block::Text("The bug is in the iterator.".into()),
    ]);
    d.act(|s, cx| {
        s.select_thread(0, cx);
        s.current_thread_mut().unwrap().apply(crate::agent::Event::TurnEnded(Ok(crate::agent::Stop::ContextLimit)));
    });
    d.settle();
    let button = d.cx.debug_bounds("recover-context-limit").expect("recovery action in the transcript");
    d.cx.simulate_click(button.center(), Modifiers::none());
    d.settle();
    d.read(|s| {
        let fresh = s.current_thread().unwrap();
        assert_ne!(fresh.id, original);
        assert!(matches!(&fresh.blocks[..], [Block::Handoff { brief, .. }] if brief.contains("Fix the parser") && brief.contains("bug is in the iterator")));
        assert!(s.current_project().threads.iter().find(|t| t.id == original).unwrap().context_limit_reached());
    });
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A run Chat paused at its own cap says it isn't a token limit, and one click carries on.
#[gpui::test]
fn a_paused_run_continues_from_the_transcript(cx: &mut TestAppContext) {
    use crate::model::Block;

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    add_thread(&mut d, "Long merge", vec![Block::User(crate::model::Message::now("Merge the branch")), Block::Text("Resolving conflicts.".into())]);
    d.act(|s, cx| {
        s.select_thread(0, cx);
        s.current_thread_mut().unwrap().apply(crate::agent::Event::TurnEnded(Ok(crate::agent::Stop::Paused)));
    });
    d.settle();
    d.read(|s| {
        let thread = s.current_thread().unwrap();
        assert!(thread.paused());
        assert!(thread.blocks.iter().any(|b| matches!(b, Block::Notice(n) if n == crate::model::PAUSED_NOTICE)));
        assert!(!thread.blocks.iter().any(|b| matches!(b, Block::Notice(n) if n.contains("token or turn limit"))));
    });
    let button = d.cx.debug_bounds("continue-paused").expect("continue action in the transcript");
    d.cx.simulate_click(button.center(), Modifiers::none());
    d.settle();
    d.read(|s| {
        let thread = s.current_thread().unwrap();
        assert!(!thread.paused());
        assert!(matches!(thread.blocks.iter().rev().find_map(|b| if let Block::User(m) = b { Some(m.text.as_ref()) } else { None }), Some("Continue")));
    });
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The limit in the status bar opens the usage widget, with the week's bar and
/// the five-hour clock; a second click, Escape or a click away closes it.
#[gpui::test]
fn opens_the_usage_widget(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("explain it", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    // The mock agent reports its limits when a turn ends.
    d.wait("the agent's limits", 60, |d| d.cx.debug_bounds("rate-limit").is_some());
    let click = |d: &mut Driver| {
        // A click just after a click away closed it counts as that close.
        std::thread::sleep(Duration::from_millis(450));
        let item = d.cx.debug_bounds("rate-limit").unwrap();
        d.cx.simulate_click(item.center(), Modifiers::none());
        d.settle();
    };
    click(&mut d);
    assert!(d.read(|s| s.usage_open()), "a click opens the widget");
    let pop = d.cx.debug_bounds("usage-popover").expect("the widget is drawn");
    let item = d.cx.debug_bounds("rate-limit").unwrap();
    assert!(pop.bottom() <= item.top(), "it opens above the status bar");
    click(&mut d);
    assert!(!d.read(|s| s.usage_open()), "a second click closes it");
    click(&mut d);
    d.keys("escape");
    assert!(!d.read(|s| s.usage_open()), "Escape closes it");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A finished turn is counted: "Chat" in the title bar opens the dashboard
/// with its tokens, spend and tools, a range can be picked, and Escape closes it.
#[gpui::test]
fn counts_turns_on_the_dashboard(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("greet the user", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    // Allow the edit it asks about.
    d.wait("the permission request", 60, |d| d.read(|s| s.current_thread().is_some_and(|t| t.awaiting_user())));
    let id = d.read(|s| {
        s.current_thread().unwrap().blocks.iter().find_map(|b| match b {
            crate::model::Block::Permission(p) if p.chosen.is_none() => Some(p.id),
            _ => None,
        })
    });
    d.act(|s, cx| s.answer(s.current_thread().unwrap().id, id.unwrap(), Some(("yes".into(), "Allow".into())), cx));
    d.wait("the turn to finish", 60, |d| d.read(|s| s.current_thread().is_some_and(|t| t.turn_began.is_none() && !t.blocks.is_empty())));
    let chat = d.cx.debug_bounds("open-dashboard").expect("Chat is in the title bar");
    d.cx.simulate_click(chat.center(), Modifiers::none());
    d.wait("the dashboard's numbers", 30, |d| d.read(|s| s.dashboard.as_ref().is_some_and(|d| d.stats.is_some())));
    assert!(d.cx.debug_bounds("dashboard").is_some(), "it's drawn in place of the threads");
    let stats = d.read(|s| s.dashboard.as_ref().and_then(|d| d.stats.clone()).unwrap());
    assert_eq!(stats.turns, 1);
    assert_eq!(stats.tokens, 42_500, "the mock agent's turn, cache included");
    assert_eq!(stats.models, vec![("mock-large".to_string(), 900)]);
    assert!(stats.cost > 0., "the session's cost went up during the turn");
    assert!(stats.tools.iter().any(|(k, n, _)| k == "Run" && *n >= 1), "tools counted: {:?}", stats.tools);
    assert!(stats.weeks.last().is_some_and(|w| w.adds > 0), "lines changed counted");
    assert_eq!((stats.allowed, stats.denied), (1, 0));

    d.act(|s, cx| s.set_range(crate::stats::Range::Year, cx));
    assert_eq!(d.read(|s| s.dashboard.as_ref().map(|d| d.range)), Some(crate::stats::Range::Year));
    d.keys("escape");
    assert!(d.read(|s| !s.dashboard_open()), "Escape closes it");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A PIN mission from the status bar: offered, accepted, hidden, asked for
/// after turns end, missed twice, and put away by clicking elsewhere.
#[gpui::test]
fn plays_a_pin_mission_from_the_status_bar(cx: &mut TestAppContext) {
    use crate::missions::Phase;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let mail = d.cx.debug_bounds("mission-button").expect("the mail icon is in the status bar");
    d.cx.simulate_click(mail.center(), Modifiers::none());
    d.settle();
    assert!(d.read(|s| !s.mission_ui.open), "with no mission it does nothing");

    d.act(|s, cx| {
        s.missions.offer(crate::model::now_ms());
        cx.notify();
    });
    d.settle();
    d.cx.simulate_click(mail.center(), Modifiers::none());
    d.settle();
    assert!(d.cx.debug_bounds("mission-card").is_some(), "the card opens above the icon");
    let accept = d.cx.debug_bounds("mission-accept").expect("an offer to accept");
    d.cx.simulate_click(accept.center(), Modifiers::none());
    d.settle();
    let (pin, waits) = d.read(|s| {
        let m = s.missions.active.as_ref().unwrap();
        assert!(matches!(m.phase, Phase::Showing { .. }));
        (m.pin.clone(), m.wait_turns)
    });

    // The test's clock moves timers only when told to; the mission reads the real one.
    d.wait("the PIN to hide", 30, |d| {
        d.cx.executor().advance_clock(Duration::from_millis(250));
        d.read(|s| s.missions.active.as_ref().is_some_and(|m| matches!(m.phase, Phase::Waiting { .. })))
    });
    assert!(d.read(|s| !s.mission_ui.open), "the card goes with the digits");
    for _ in 0..waits {
        d.act(|s, cx| s.mission_turn_ended(cx));
    }
    assert!(d.read(|s| matches!(s.missions.active.as_ref().unwrap().phase, Phase::Recall { tries: 0 })));

    // Two wrong answers, typed.
    d.cx.simulate_click(mail.center(), Modifiers::none());
    d.settle();
    let wrong: String = pin.chars().map(|c| if c == '0' { '1' } else { '0' }).collect();
    let typed = wrong.chars().map(String::from).collect::<Vec<_>>().join(" ");
    d.keys(&typed);
    assert!(d.read(|s| matches!(s.missions.active.as_ref().unwrap().phase, Phase::Recall { tries: 1 })));
    d.wait("the shake", 10, |d| {
        d.cx.executor().advance_clock(Duration::from_millis(100));
        d.read(|s| s.mission_ui.entry.is_empty())
    });
    d.keys(&typed);
    assert!(d.read(|s| matches!(s.missions.active.as_ref().unwrap().phase, Phase::Done { solved: false })));
    assert_eq!(d.read(|s| s.missions.streak), 0);
    assert!(d.cx.debug_bounds("mission-card").is_some(), "the PIN is shown, not put away");

    // A click elsewhere puts it away and empties the mailbox.
    let card = d.cx.debug_bounds("mission-card").unwrap();
    d.cx.simulate_click(card.origin - point(px(0.), px(40.)) + point(px(300.), px(0.)), Modifiers::none());
    d.settle();
    assert!(d.read(|s| !s.mission_ui.open && s.missions.active.is_none()));

    // Saved off the main thread: give it a moment, then read it back.
    let db = d.read(|s| s.store.as_ref().unwrap().path().to_path_buf());
    let start = Instant::now();
    let saved = loop {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let row: Option<(String, Option<bool>)> = conn.query_row("SELECT phase, solved FROM missions", [], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        if row.as_ref().is_some_and(|r| r.0 == "done") || start.elapsed() > Duration::from_secs(5) {
            break row;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(saved, Some(("done".into(), Some(false))));

    // Turned off, the icon goes.
    d.act(|s, cx| s.set_missions(false, cx));
    let ws = d.ws.clone();
    assert!(d.cx.update(|_, cx| ws.update(cx, |s, cx| s.mission_button(cx).is_none())));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Files dragged from Finder over the Files page: a folder row is where they'd
/// land, a file row means its folder, the rest of the page the project, and a
/// closed folder rested on opens.
#[gpui::test]
fn drags_files_into_folders(cx: &mut TestAppContext) {
    use gpui::{ExternalPaths, FileDropEvent};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.act(|s, cx| {
        s.side = super::Side::Files;
        s.side_open = true;
        cx.notify();
    });
    let row = |d: &mut Driver, name: &str| {
        let key: &'static str = Box::leak(format!("file-row:{name}").into_boxed_str());
        d.cx.debug_bounds(key).unwrap_or_else(|| panic!("{name} isn't drawn")).center()
    };
    let landing = |d: &mut Driver| d.read(|s| s.file_drop.as_ref().map(|f| f.target.clone()));
    let src = project.join("src");

    let at = row(&mut d, "src");
    d.cx.simulate_event(FileDropEvent::Entered { position: at, paths: ExternalPaths::default() });
    d.cx.simulate_event(FileDropEvent::Pending { position: at });
    d.settle();
    assert_eq!(landing(&mut d), Some(src.clone()), "over a folder: into it");
    assert!(d.read(|s| !s.expanded.contains(&project.join("src"))), "not open yet");
    d.cx.executor().advance_clock(super::SPRING_DELAY + Duration::from_millis(50));
    d.settle();
    assert!(d.read(|s| s.expanded.contains(&project.join("src"))), "rested on, it opens");

    let at = row(&mut d, "util.rs");
    d.cx.simulate_event(FileDropEvent::Pending { position: at });
    d.settle();
    assert_eq!(landing(&mut d), Some(src.clone()), "over a file: beside it");

    let at = row(&mut d, "notes.go");
    d.cx.simulate_event(FileDropEvent::Pending { position: at });
    d.settle();
    assert_eq!(landing(&mut d), Some(project.clone()), "a file at the top: the project");

    // Off the Files page altogether: nowhere.
    d.cx.simulate_event(FileDropEvent::Pending { position: point(px(20.), px(300.)) });
    d.settle();
    assert_eq!(landing(&mut d), None);

    let at = row(&mut d, "main.rs");
    d.cx.simulate_event(FileDropEvent::Pending { position: at });
    d.cx.simulate_event(FileDropEvent::Submit { position: at });
    d.settle();
    assert!(d.read(|s| s.file_drop.is_none()), "taken up by the drop");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A new file is named in a field by where it was asked for; a path makes the
/// folders on the way, and the file opens. A taken name keeps the field open.
#[gpui::test]
fn makes_files_and_folders_from_the_files_page(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.act(|s, cx| {
        s.side = super::Side::Files;
        s.side_open = true;
        cx.notify();
    });
    d.settle();
    // The header's plus, with no file showing: at the top of the project.
    let plus = d.cx.debug_bounds("new-file").expect("a New file button in the header");
    d.cx.simulate_click(plus.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.creating.clone()), Some((project.clone(), false)));
    assert!(d.cx.debug_bounds("create-file").is_some(), "the name field shows");
    d.cx.simulate_input("ui/button.rs");
    d.keys("enter");
    let made = project.join("ui/button.rs");
    assert!(made.is_file(), "the file and its folder are made");
    assert!(d.read(|s| s.creating.is_none()));
    assert_eq!(d.active(), TabKind::File(made.clone()), "and it opens");
    assert!(d.read(|s| s.expanded.contains(&project.join("ui"))), "its folder is open in the tree");
    assert!(d.cx.debug_bounds("file-row:button.rs").is_some(), "where it shows");

    // The same name again: nothing is replaced, and the field stays.
    std::fs::write(&made, "kept").unwrap();
    let ws = d.ws.clone();
    let ui = project.join("ui");
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.start_create(ui, false, point(px(300.), px(200.)), window, cx)));
    d.settle();
    d.cx.simulate_input("button.rs");
    d.keys("enter");
    assert!(d.read(|s| s.creating.is_some()), "still asking");
    assert_eq!(std::fs::read_to_string(&made).unwrap(), "kept");
    // A name that climbs out of the folder isn't one.
    let input = d.read(|s| s.create_input.clone());
    d.cx.update(|window, cx| input.update(cx, |i, cx| i.set_value("../../escape.rs", window, cx)));
    d.keys("enter");
    assert!(d.read(|s| s.creating.is_some()));
    assert!(!project.parent().unwrap().join("escape.rs").exists());
    d.keys("escape");
    assert!(d.read(|s| s.creating.is_none()), "escape lets it go");

    // A folder, from a row's menu.
    let ws = d.ws.clone();
    let src = project.join("src");
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.start_create(src, true, point(px(300.), px(200.)), window, cx)));
    d.settle();
    d.cx.simulate_input("deep/er");
    d.keys("enter");
    assert!(project.join("src/deep/er").is_dir());
    assert!(d.read(|s| s.expanded.contains(&project.join("src/deep/er"))));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A row dragged onto a folder moves there, and what's open follows: the tab,
/// its unsaved text and the folders open in the tree.
#[gpui::test]
fn drags_a_file_to_another_folder(cx: &mut TestAppContext) {
    use gpui::MouseButton;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    std::fs::create_dir_all(project.join("lib")).unwrap();
    let mut d = boot(cx, &config);
    let (from, to) = (project.join("notes.go"), project.join("lib/notes.go"));
    let opened = from.clone();
    d.act(move |s, cx| {
        s.side = super::Side::Files;
        s.side_open = true;
        s.open(TabKind::File(opened), cx);
    });
    d.settle();
    let row = |d: &mut Driver, name: &str| {
        let key: &'static str = Box::leak(format!("file-row:{name}").into_boxed_str());
        d.cx.debug_bounds(key).unwrap_or_else(|| panic!("{name} isn't drawn")).center()
    };
    let drag = |d: &mut Driver, from: Point<Pixels>, to: Point<Pixels>| {
        d.cx.simulate_mouse_move(from, None, Modifiers::none());
        d.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        d.cx.simulate_mouse_move(from + point(px(0.), px(8.)), Some(MouseButton::Left), Modifiers::none());
        d.settle();
        d.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        d.settle();
    };
    let (start, end) = (row(&mut d, "notes.go"), row(&mut d, "lib"));
    drag(&mut d, start, end);
    assert_eq!(d.read(|s| s.file_drop.as_ref().map(|f| f.target.clone())), Some(project.join("lib")), "over a folder: into it");
    d.cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    d.settle();
    assert!(to.is_file() && !from.exists(), "the file moved");
    assert!(d.read(|s| s.tabs.iter().any(|t| t.kind == TabKind::File(to.clone()))), "its tab follows");
    assert!(d.read(|s| !s.tabs.iter().any(|t| t.kind == TabKind::File(from.clone())) && !s.files.contains_key(&from)));
    assert!(d.read(|s| matches!(s.files.get(&to), Some(Ok(_)))), "still showing its lines");
    assert!(d.read(|s| s.expanded.contains(&project.join("lib"))), "the folder it landed in opens");

    // Dropped where it already is: nothing happens.
    let at = row(&mut d, "notes.go");
    drag(&mut d, at, at + point(px(4.), px(2.)));
    d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    d.settle();
    assert!(to.is_file());

    // A folder goes with what's inside; a name taken where it lands stays put.
    let (start, end) = (row(&mut d, "lib"), row(&mut d, "src"));
    drag(&mut d, start, end);
    d.cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    d.settle();
    let moved = project.join("src/lib/notes.go");
    assert!(moved.is_file(), "the folder moved whole");
    assert!(d.read(|s| s.tabs.iter().any(|t| t.kind == TabKind::File(moved.clone()))), "the open file inside follows");
    assert!(d.read(|s| s.expanded.contains(&project.join("src/lib")) && !s.expanded.contains(&project.join("lib"))));
    std::fs::write(project.join("util.rs"), "top").unwrap();
    let ws = d.ws.clone();
    let (clash, src) = (project.join("util.rs"), project.join("src"));
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.move_file(clash, src, window, cx)));
    assert!(project.join("util.rs").is_file(), "nothing is replaced");
    assert_ne!(std::fs::read_to_string(project.join("src/util.rs")).unwrap(), "top");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn right_sidebar_keeps_its_dragged_width_when_threads_toggle(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let starting = d.cx.debug_bounds("right-sidebar").expect("right sidebar");
    let edge = d.cx.debug_bounds("right-sidebar-edge").expect("resize handle").center();
    let to = edge - point(px(60.), px(0.));
    d.cx.simulate_mouse_down(edge, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_move(edge - point(px(8.), px(0.)), MouseButton::Left, Modifiers::none());
    d.settle();
    d.cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    d.settle();
    let resized = d.cx.debug_bounds("right-sidebar").expect("resized sidebar");
    assert_eq!(resized.size.width, starting.size.width + px(60.));

    for open in [false, true] {
        d.keys("cmd-b");
        assert!(d.read(|s| s.threads_open == open));
        assert_eq!(d.cx.debug_bounds("right-sidebar"), Some(resized));
        d.wait("thread sidebar animation", 2, |d| d.read(|s| s.threads_motion.finished()));
        assert_eq!(d.cx.debug_bounds("right-sidebar"), Some(resized));
    }
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn composer_stays_in_view_when_threads_collapse(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    add_thread(&mut d, "Existing thread", vec![
        crate::model::Block::User(crate::model::Message::now("Hello")),
        crate::model::Block::Text("Hi!".into()),
    ]);
    d.act(|s, cx| s.select_thread(0, cx));
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        let input = ws.read(cx).composer.clone();
        input.update(cx, |input, cx| input.focus(window, cx));
    });
    d.settle();
    let viewport = d.cx.update(|window, _| window.viewport_size());

    for keys in ["a", "cmd-b b", "c"] {
        d.keys(keys);
        let composer = d.cx.debug_bounds("composer").expect("composer frame");
        let chat = d.cx.debug_bounds("chat").expect("chat frame");
        assert!(composer.bottom() <= viewport.height, "{composer:?} spills outside {viewport:?}");
        assert!(composer.right() <= chat.right(), "{composer:?} spills outside {chat:?}");
    }
    d.wait("thread sidebar animation", 2, |d| d.read(|s| s.threads_motion.finished()));
    let composer = d.cx.debug_bounds("composer").expect("composer frame after collapsing");
    assert!(composer.bottom() <= viewport.height, "{composer:?} spills outside {viewport:?}");
    assert_eq!(d.cx.update(|_, cx| ws.read(cx).composer.read(cx).value().to_string()), "abc");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A row of the Files page goes to the Trash from ⌘ ⌫, once confirmed; what
/// was open on it, or inside it, closes.
#[gpui::test]
fn files_sidebar_reuses_preview_tabs_and_keeps_double_clicked_or_edited_files(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    std::fs::write(project.join("Cargo.lock"), "").unwrap();
    let mut d = boot(cx, &config);
    d.act(|s, _| {
        s.side = super::Side::Files;
        s.side_open = true;
    });
    let notes = TabKind::File(project.join("notes.go"));
    let manifest = TabKind::File(project.join("Cargo.toml"));
    let lockfile = TabKind::File(project.join("Cargo.lock"));
    let click = |d: &mut Driver, row: &'static str, count| {
        let position = d.cx.debug_bounds(row).expect("file row").center();
        let modifiers = Modifiers::none();
        let button = MouseButton::Left;
        d.cx.simulate_event(MouseDownEvent { button, position, modifiers, click_count: count, first_mouse: false });
        d.cx.simulate_event(gpui::MouseUpEvent { button, position, modifiers, click_count: count });
        d.settle();
    };
    click(&mut d, "file-row:notes.go", 1);
    assert!(d.read(|s| s.tabs[s.active].preview));
    let slot = d.read(|s| s.active);
    click(&mut d, "file-row:Cargo.toml", 1);
    assert_eq!(d.active(), manifest);
    assert!(d.read(|s| s.active == slot && s.tabs.len() == 2 && s.tabs[slot].preview));
    click(&mut d, "file-row:Cargo.toml", 2);
    click(&mut d, "file-row:notes.go", 1);
    assert_eq!(d.active(), notes);
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.update(cx, |s, cx| {
        let TabKind::File(path) = &notes else { unreachable!() };
        s.settings.save_mode = crate::settings::SaveMode::Manual;
        let editor = s.edits[path].input.clone();
        // As if typed: since GPUI Kit 1.0 `set_value` tells no one.
        editor.update(cx, |editor, cx| {
            editor.set_value("unsaved", window, cx);
            cx.emit(gpui_component::input::InputEvent::Change);
        });
    }));
    d.settle();
    click(&mut d, "file-row:Cargo.lock", 1);
    assert!(d.read(|s| s.tabs.iter().any(|t| t.kind == notes && !t.preview) && s.tabs.iter().any(|t| t.kind == manifest && !t.preview)));
    assert_eq!(d.active(), lockfile);
    assert!(d.read(|s| s.tabs[s.active].preview));
    assert!(!d.read(|s| s.settings.project_tabs[&s.current_project().key()].tabs.iter().any(|t| {
        t.kind == crate::settings::SavedTabKind::File(project.join("Cargo.lock"))
    })));
    d.keys("cmd-,");
    let search = d.read(|s| s.prefs_search.clone());
    d.cx.update(|window, cx| search.update(cx, |i, cx| i.set_value("Preview tabs", window, cx)));
    d.wait("the preview tabs setting", 2, |d| d.cx.debug_bounds("pref-preview-tabs").is_some() && d.read(|s| s.prefs_motion.finished()));
    let switch = d.cx.debug_bounds("pref-preview-tabs").unwrap().center();
    d.cx.simulate_click(switch, Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.settings.preview_tabs), Some(false));
    assert!(d.read(|s| s.tabs.iter().all(|t| !t.preview)));
    d.keys("escape");
    d.act(|s, cx| s.close(s.active, cx));
    click(&mut d, "file-row:Cargo.lock", 1);
    assert!(d.read(|s| !s.tabs[s.active].preview));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn closing_from_a_pinned_tab_skips_pinned_tabs(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let pinned = TabKind::File(project.join("Cargo.toml"));
    let next = TabKind::File(project.join("notes.go"));
    d.act(|s, cx| {
        s.open(pinned.clone(), cx);
        s.toggle_pin(s.active, cx);
        s.open(next.clone(), cx);
        s.open(pinned.clone(), cx);
    });
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.read(cx).focus.clone().focus(window, cx));
    d.keys("cmd-w");
    assert_eq!(d.active(), pinned);
    assert!(d.read(|s| !s.tabs.iter().any(|tab| tab.kind == next)));
    d.keys("cmd-w");
    assert_eq!(d.active(), pinned);
    d.act(|s, cx| s.toggle_pin(s.active, cx));
    d.keys("cmd-w");
    assert_eq!(d.active(), TabKind::Chat);
    assert_eq!(d.read(|s| s.tabs.len()), 1);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn trashes_files_from_the_files_page(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let notes = project.join("notes.go");
    let opened = notes.clone();
    d.act(move |s, cx| {
        s.side = super::Side::Files;
        s.side_open = true;
        s.open(TabKind::File(opened), cx);
    });
    d.settle();
    let row = |d: &mut Driver, name: &str| {
        let key: &'static str = Box::leak(format!("file-row:{name}").into_boxed_str());
        d.cx.debug_bounds(key).unwrap_or_else(|| panic!("{name} isn't drawn")).center()
    };
    // A click picks the row and gives the page the keys; ⌘ ⌫ asks first.
    let at = row(&mut d, "notes.go");
    d.cx.simulate_click(at, Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.file_selected.clone()), Some(notes.clone()));
    d.keys("cmd-backspace");
    assert!(d.cx.has_pending_prompt(), "it asks before anything goes");
    assert!(notes.is_file());
    d.cx.simulate_prompt_answer("Cancel");
    d.settle();
    assert!(notes.is_file(), "Cancel keeps it");
    d.keys("cmd-backspace");
    d.cx.simulate_prompt_answer(chat_core::text!("Move to {TRASH}"));
    d.settle();
    assert!(!notes.exists(), "the file is gone");
    assert!(d.read(|s| !s.tabs.iter().any(|t| t.kind == TabKind::File(notes.clone())) && !s.files.contains_key(&notes)), "and its tab");
    assert!(d.read(|s| !s.listings[&project].iter().any(|e| e.path == notes)), "and its row");
    assert_eq!(d.read(|s| s.file_selected.clone()), None);

    // A folder goes whole, with the tabs of what's inside.
    let (src, main) = (project.join("src"), project.join("src/main.rs"));
    let (folder, inside) = (src.clone(), main.clone());
    d.act(move |s, cx| {
        s.toggle_folder(&folder, cx);
        s.open(TabKind::File(inside), cx);
    });
    let gone = src.clone();
    d.act(move |s, cx| s.trash_path(&gone, Point::default(), cx));
    assert!(!src.exists());
    assert!(d.read(|s| !s.tabs.iter().any(|t| matches!(&t.kind, TabKind::File(p) if p.starts_with(&src))) && !s.expanded.contains(&src)));
    assert_eq!(d.active(), TabKind::Chat);

    // The project's own folder stays.
    let ws = d.ws.clone();
    let root = project.clone();
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.confirm_trash(root, window, cx)));
    assert!(!d.cx.has_pending_prompt());
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A file tab can be pinned from the Files page: it moves up beside the chat,
/// survives closing, and can still go to a window of its own.
#[gpui::test]
fn pins_files(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let (notes, main) = (project.join("notes.go"), project.join("src/main.rs"));
    let (first, second) = (notes.clone(), main.clone());
    d.act(move |s, cx| {
        s.open(TabKind::File(first), cx);
        s.open(TabKind::File(second), cx);
    });
    d.settle();
    let place = |d: &mut Driver, path: &PathBuf| {
        let kind = TabKind::File(path.clone());
        d.read(move |s| s.tabs.iter().position(|t| t.kind == kind))
    };

    // Pinning from the Files page moves the tab up beside the chat, and it stays shown.
    let pin = main.clone();
    d.act(move |s, cx| s.toggle_pin_file(pin, cx));
    d.settle();
    assert_eq!(place(&mut d, &main), Some(1), "pinned right after the chat");
    assert!(d.read(|s| s.file_pinned(&main) && !s.file_pinned(&notes)));
    assert_eq!(d.read(|s| s.active), 1, "the tab that was showing still is");

    // A pinned tab isn't closed with the rest, or on its own.
    d.act(|s, cx| s.close_others(0, cx));
    d.settle();
    assert_eq!(place(&mut d, &notes), None);
    assert_eq!(place(&mut d, &main), Some(1), "close others keeps it");
    d.act(|s, cx| s.close(1, cx));
    assert_eq!(place(&mut d, &main), Some(1), "close leaves it be");

    // A file that isn't open opens pinned.
    let pin = notes.clone();
    d.act(move |s, cx| s.toggle_pin_file(pin, cx));
    d.settle();
    assert_eq!(place(&mut d, &notes), Some(2), "it joins the end of the pinned run");
    assert!(d.read(|s| s.file_pinned(&notes)));

    // Unpinning lets it close again.
    let unpin = main.clone();
    d.act(move |s, cx| s.toggle_pin_file(unpin, cx));
    d.settle();
    assert!(d.read(|s| !s.file_pinned(&main)));
    let at = place(&mut d, &main).unwrap();
    d.act(move |s, cx| s.close(at, cx));
    d.settle();
    assert_eq!(place(&mut d, &main), None);

    // A pinned file can still move to a window of its own.
    let at = place(&mut d, &notes).unwrap();
    d.act(move |s, cx| s.detach(at, cx));
    d.settle();
    assert_eq!(place(&mut d, &notes), None, "its tab goes");
    assert!(d.read(|s| s.in_popout(&notes)), "into a window");
}

/// The rail's plus opens a popover beside it. The first folder picked names
/// the project; more can be added, and it lands on the rail with them all.
#[gpui::test]
fn adds_a_project_from_the_rail(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let plus = d.cx.debug_bounds("add-project").expect("the plus button is drawn");
    d.cx.simulate_click(plus.center(), Modifiers::none());
    d.settle();
    let pop = d.cx.debug_bounds("new-project").expect("a click opens the popover");
    assert!(pop.left() >= plus.right(), "it opens to the right of the button");

    let base = project.parent().unwrap().to_path_buf();
    let (one, two) = (base.join("alpha"), base.join("beta"));
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    let ws = d.ws.clone();
    let pick = |d: &mut Driver, paths: Vec<PathBuf>| {
        let ws = ws.clone();
        d.cx.update(|window, cx| ws.update(cx, |s, cx| s.add_new_project_folders(paths, window, cx)));
        d.settle();
    };
    pick(&mut d, vec![one.clone()]);
    let name = |d: &mut Driver| {
        let ws = d.ws.clone();
        d.cx.update(|_, cx| ws.read(cx).new_project_input.read(cx).value().to_string())
    };
    assert_eq!(name(&mut d), "alpha", "named after the first folder");
    pick(&mut d, vec![two.clone(), one.clone()]);
    assert_eq!(name(&mut d), "alpha", "later folders leave the name be");
    assert_eq!(d.read(|s| s.new_project.clone()), Some(vec![one.clone(), two.clone()]));

    d.keys("backspace");
    d.cx.simulate_input("Both");
    d.keys("enter");
    d.settle();
    assert!(d.read(|s| s.new_project.is_none()), "Enter adds it and closes the popover");
    let (name, path, folders) = d.read(|s| {
        let p = s.current_project();
        (p.name.clone(), p.path.clone(), p.folders.clone())
    });
    assert_eq!((name.as_str(), path, folders), ("Both", Some(one), vec![two]));

    d.cx.simulate_click(plus.center(), Modifiers::none());
    d.settle();
    d.keys("escape");
    assert!(d.read(|s| s.new_project.is_none()), "Escape closes it");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A new project whose folders are other projects' main ones leaves those as
/// they were: it is based in its first folder, with its own threads.
#[gpui::test]
fn adding_an_existing_projects_folder_leaves_it_be(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let before = d.read(|s| s.projects.iter().map(|p| (p.name.clone(), p.path.clone(), p.folders.clone())).collect::<Vec<_>>());
    let other = project.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let ws = d.ws.clone();
    let (existing, more) = (project.clone(), other.clone());
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| s.add_project(&super::AddProject, window, cx))
    });
    d.settle();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| s.add_new_project_folders(vec![existing, more], window, cx))
    });
    d.settle();
    d.keys("backspace");
    d.cx.simulate_input("Both");
    d.keys("enter");
    let after = d.read(|s| s.projects.iter().map(|p| (p.name.clone(), p.path.clone(), p.folders.clone())).collect::<Vec<_>>());
    assert_eq!(&after[..before.len()], &before[..], "the existing project is untouched");
    assert_eq!(after.len(), before.len() + 1, "a new project is added");
    assert_eq!(after.last().unwrap(), &("Both".to_string(), Some(project.clone()), vec![other.clone()]));
    let (old, new) = d.read(|s| (s.projects[before.len() - 1].key(), s.projects.last().unwrap().key()));
    assert_ne!(old, new, "the two don't share threads");
    // Both folders already projects' main ones, as with a backend and a mobile app.
    d.act(|s, _| s.projects.push(crate::model::Project::open(crate::settings::ProjectEntry { path: other.clone(), name: None, folders: vec![], key: None, icon: None })));
    let count = d.read(|s| s.projects.len());
    let (a, b) = (project.clone(), other.clone());
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.add_project(&super::AddProject, window, cx)));
    d.settle();
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.add_new_project_folders(vec![b, a], window, cx)));
    d.settle();
    d.keys("enter");
    assert_eq!(d.read(|s| s.projects.len()), count + 1, "it is still added");
    // The same main folder with the same others, in another order, is that project.
    let third = project.parent().unwrap().join("third");
    std::fs::create_dir_all(&third).unwrap();
    let both = d.read(|s| s.projects.len() - 1);
    d.act(|s, _| s.projects[both].folders.push(third.clone()));
    let open = |d: &mut Driver, folders: Vec<PathBuf>| {
        d.cx.update(|window, cx| ws.update(cx, |s, cx| s.add_project(&super::AddProject, window, cx)));
        d.settle();
        d.cx.update(|window, cx| ws.update(cx, |s, cx| s.add_new_project_folders(folders, window, cx)));
        d.settle();
        d.keys("enter");
    };
    open(&mut d, vec![other.clone(), third.clone(), project.clone()]);
    assert_eq!(d.read(|s| (s.projects.len(), s.project)), (count + 1, both), "it opens rather than adding again");
    open(&mut d, vec![third.clone(), other.clone(), project.clone()]);
    assert_eq!(d.read(|s| s.projects.len()), count + 2, "another main folder is another project");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// `chat <folder>` from a terminal: a folder becomes a project and is selected,
/// the same folder (spelled another way) selects it again instead of adding a
/// second one, and something that isn't a folder is ignored.
#[gpui::test]
fn opening_a_folder_from_the_terminal_adds_or_selects_its_project(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let before = d.read(|s| s.projects.len());
    let fresh = project.parent().unwrap().join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    let ws = d.ws.clone();
    let open = |d: &mut Driver, path: PathBuf| {
        d.cx.update(|_, cx| ws.update(cx, |s, cx| s.open_folder(path, cx)));
        d.settle();
    };
    open(&mut d, fresh.clone());
    assert_eq!(d.read(|s| s.projects.len()), before + 1, "a new folder becomes a project");
    let added = d.read(|s| s.project);
    assert_eq!(added, before, "and it is the one shown");
    assert_eq!(d.read(|s| s.projects[added].name.clone()), "fresh", "named after its folder");
    // Another way of writing the same folder, as `chat .` and `chat ../fresh` would.
    open(&mut d, fresh.join("."));
    assert_eq!(d.read(|s| s.projects.len()), before + 1, "the same folder is not added twice");
    d.act(|s, _| s.project = 0);
    open(&mut d, fresh.clone());
    assert_eq!(d.read(|s| s.project), added, "it is selected again");
    // Not a folder: a file, and a path that is not there.
    let file = fresh.join("note.txt");
    std::fs::write(&file, "hi").unwrap();
    open(&mut d, file);
    open(&mut d, fresh.join("missing"));
    assert_eq!(d.read(|s| s.projects.len()), before + 1, "files and missing paths add nothing");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A phone pairs, is let in only once accepted, sees projects, threads and a
/// transcript, starts a thread, answers the permission it asks, and is turned
/// away once removed. Messages are fed in as the transport would deliver them.
#[gpui::test]
fn serves_a_paired_phone(cx: &mut TestAppContext) {
    use crate::remote::Incoming;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let sent = |d: &mut Driver, conn: u64, kind: &str| -> Vec<serde_json::Value> {
        d.read(|s| {
            s.remote.log.borrow().iter()
                .filter(|(c, _)| *c == conn)
                .filter_map(|(_, t)| serde_json::from_str::<serde_json::Value>(t).ok())
                .filter(|v| v["type"] == kind)
                .collect()
        })
    };
    let line = |d: &mut Driver, conn: u64, value: serde_json::Value| {
        d.act(|s, cx| s.remote_incoming(Incoming::Line { conn, line: value.to_string() }, cx));
    };

    d.act(|s, cx| s.set_remote_enabled(true, cx));
    // The phone button opens the devices popover over the rail.
    d.act(|s, cx| s.toggle_remote(cx));
    assert!(d.cx.debug_bounds("remote-popover").is_some(), "the popover is drawn");
    d.act(|s, cx| s.start_pairing(cx));
    assert!(d.cx.debug_bounds("remote-popover").is_some(), "and the QR code in it");
    let mac = d.read(|s| s.remote.mac_id()).expect("the endpoint is up");
    let secret = d.read(|s| s.remote.pairing_secret()).expect("pairing");

    // A phone without the secret is turned away.
    d.act(|s, cx| s.remote_incoming(Incoming::Hello { conn: 9, device: "stranger".into(), name: "X".into(), secret: Some("wrong".into()) }, cx));
    assert_eq!(sent(&mut d, 9, "rejected").len(), 1);

    // With it, it waits for the Mac, seeing the same code the phone computes.
    d.act(|s, cx| s.remote_incoming(Incoming::Hello { conn: 1, device: "phone".into(), name: "Test phone".into(), secret: Some(secret.clone()) }, cx));
    let pairing = sent(&mut d, 1, "pairing");
    assert_eq!(pairing[0]["code"], crate::remote::pair_code(&mac, "phone", &secret));
    line(&mut d, 1, serde_json::json!({"type": "view"}));
    assert!(sent(&mut d, 1, "projects").is_empty(), "nothing shown before it's accepted");

    assert!(d.cx.debug_bounds("remote-popover").is_some(), "the code to compare");
    d.act(|s, cx| s.end_pairing(true, cx));
    assert!(d.cx.debug_bounds("remote-popover").is_some(), "back to the device list");
    assert_eq!(sent(&mut d, 1, "paired").len(), 1);
    assert_eq!(d.read(|s| s.remote.devices()), vec!["phone".to_string()]);
    let projects = sent(&mut d, 1, "projects");
    let key = project.display().to_string();
    assert!(projects.last().unwrap()["projects"].as_array().unwrap().iter().any(|p| p["key"] == key.as_str()), "the project is listed");

    // Projects dragged on the phone move on the rail, as dragged there.
    let base = project.parent().unwrap().to_path_buf();
    for name in ["second", "third"] {
        std::fs::create_dir_all(base.join(name)).unwrap();
        d.act(|s, cx| s.open_folder(base.join(name), cx));
    }
    let rail = |d: &mut Driver| -> Vec<String> { d.read(|s| s.projects.iter().map(super::remote::project_key).collect()) };
    let order = rail(&mut d);
    assert_eq!(order.len(), 4, "chats and three projects");
    let (a, b, c) = (order[1].clone(), order[2].clone(), order[3].clone());
    line(&mut d, 1, serde_json::json!({"type": "move_project", "project": c, "before": a}));
    assert_eq!(rail(&mut d)[1..], [c.clone(), a.clone(), b.clone()], "moved above");
    line(&mut d, 1, serde_json::json!({"type": "move_project", "project": c, "before": null}));
    assert_eq!(rail(&mut d)[1..], [a.clone(), b.clone(), c.clone()], "moved last");
    line(&mut d, 1, serde_json::json!({"type": "move_project", "project": a, "before": c}));
    assert_eq!(rail(&mut d)[1..], [b.clone(), a.clone(), c.clone()], "moved down, above another");
    line(&mut d, 1, serde_json::json!({"type": "move_project", "project": a, "before": "chats"}));
    assert_eq!(rail(&mut d)[1..], [b.clone(), a.clone(), c.clone()], "nothing goes above chats");
    let listed = sent(&mut d, 1, "projects");
    let keys: Vec<&str> = listed.last().unwrap()["projects"].as_array().unwrap().iter().filter_map(|p| p["key"].as_str()).collect();
    assert_eq!(keys[1..], [b.as_str(), a.as_str(), c.as_str()], "the phone hears the new order");

    // Start a thread from the phone; the mock agent asks before editing.
    line(&mut d, 1, serde_json::json!({"type": "new_thread", "project": key, "text": "greet the user"}));
    let id = sent(&mut d, 1, "created")[0]["thread"].as_u64().unwrap() as usize;
    line(&mut d, 1, serde_json::json!({"type": "view", "project": key, "thread": id}));
    let permission = |d: &mut Driver| {
        sent(d, 1, "thread").last().and_then(|t| {
            t["thread"]["blocks"].as_array()?.iter().find(|b| b["kind"] == "permission" && b["chosen"].is_null()).cloned()
        })
    };
    d.wait("the permission request on the phone", 60, |d| {
        d.act(|s, cx| s.remote_tick(cx));
        permission(d).is_some()
    });
    let asked = permission(&mut d).unwrap();
    assert!(asked["answers"].as_array().unwrap().iter().any(|a| a["id"] == "yes"));
    let threads = sent(&mut d, 1, "threads");
    assert!(threads.last().unwrap()["threads"].as_array().unwrap().iter().any(|t| t["id"] == id && t["waiting"] == true));

    // An answer the agent didn't offer is ignored; a real one goes through.
    line(&mut d, 1, serde_json::json!({"type": "answer", "thread": id, "permission": asked["id"], "answer": "sudo"}));
    assert!(permission(&mut d).is_some());
    line(&mut d, 1, serde_json::json!({"type": "answer", "thread": id, "permission": asked["id"], "answer": "yes"}));
    let done = |d: &mut Driver| {
        sent(d, 1, "thread").last().is_some_and(|t| {
            t["thread"]["state"] == "done"
                && t["thread"]["blocks"].as_array().unwrap().iter().any(|b| b["kind"] == "text" && b["text"].as_str().unwrap().contains("Done."))
        })
    };
    d.wait("the turn to finish on the phone", 60, |d| {
        d.act(|s, cx| s.remote_tick(cx));
        done(d)
    });

    // Beside the transcript: the Context page's contents and git's changes.
    let detail = sent(&mut d, 1, "thread").last().unwrap()["thread"].clone();
    assert!(!detail["context"]["plan"].as_array().unwrap().is_empty(), "the mock agent's plan");
    assert!(detail["context"]["files"].as_array().unwrap().iter().any(|f| f["path"] == "src/main.rs" && f["touch"] != "read"));
    d.wait("git's changes on the phone", 30, |d| {
        d.act(|s, cx| s.remote_tick(cx));
        sent(d, 1, "changes").last().is_some_and(|c| {
            c["repos"].as_array().unwrap().iter().any(|r| {
                r["unstaged"].as_array().is_some_and(|u| u.iter().any(|f| f["path"] == "src/main.rs" && f["status"] == "M"))
            })
        })
    });

    // The agent's questions, answered from the phone: an offered choice and
    // the free-text companion; a choice it didn't offer is dropped.
    line(&mut d, 1, serde_json::json!({"type": "new_thread", "project": key, "text": "a question for you"}));
    let id = sent(&mut d, 1, "created").last().unwrap()["thread"].as_u64().unwrap() as usize;
    line(&mut d, 1, serde_json::json!({"type": "view", "project": key, "thread": id}));
    let open_ask = |d: &mut Driver| {
        sent(d, 1, "thread").last().and_then(|t| {
            if t["thread"]["id"] != id {
                return None;
            }
            t["thread"]["blocks"].as_array()?.iter().find(|b| b["kind"] == "ask" && b["open"] == true).cloned()
        })
    };
    d.wait("the questions on the phone", 60, |d| {
        d.act(|s, cx| s.remote_tick(cx));
        open_ask(d).is_some()
    });
    let ask = open_ask(&mut d).unwrap();
    let first = &ask["questions"][0];
    assert_eq!(first["kind"], "single");
    assert!(first["choices"].as_array().unwrap().iter().any(|c| c["value"] == "Redis"));
    line(&mut d, 1, serde_json::json!({
        "type": "reply", "thread": id, "ask": ask["id"],
        "picks": {"question_0": ["Redis", "Mongo"], "question_0_custom": ["ignored"]},
        "typed": {"question_0_custom": "it's fast"},
    }));
    d.wait("the agent to get the answers", 60, |d| {
        d.act(|s, cx| s.remote_tick(cx));
        sent(d, 1, "thread").last().is_some_and(|t| {
            t["thread"]["blocks"].as_array().unwrap().iter().any(|b| {
                b["kind"] == "text" && b["text"].as_str().unwrap().contains("Redis") && b["text"].as_str().unwrap().contains("it's fast")
            })
        })
    });
    let answered = sent(&mut d, 1, "thread").last().unwrap()["thread"]["blocks"].as_array().unwrap().iter()
        .find(|b| b["kind"] == "ask").unwrap()["answered"].clone();
    assert!(answered.to_string().contains("Redis") && !answered.to_string().contains("Mongo"), "{answered}");
    line(&mut d, 1, serde_json::json!({"type": "reply", "thread": id, "ask": ask["id"], "skip": true}));
    assert!(sent(&mut d, 1, "ask_error").last().unwrap()["message"].as_str().unwrap().contains("already answered"));

    // Files sent ahead of a message go in as chips for the Mac's copies; a
    // token the Mac never gave out is left out.
    let shot = project.parent().unwrap().join("upload.png");
    std::fs::write(&shot, b"png").unwrap();
    let admitted = d.read(|s| s.remote.uploaded_for_test(1, "tok", shot.clone()));
    assert!(admitted, "an accepted phone may send files");
    line(&mut d, 1, serde_json::json!({
        "type": "new_thread", "project": key, "text": "what's this?",
        "files": [{"ref": "tok", "name": "IMG_0001.png"}, {"ref": "forged", "name": "secret.txt"}],
    }));
    let id = sent(&mut d, 1, "created").last().unwrap()["thread"].as_u64().unwrap() as usize;
    line(&mut d, 1, serde_json::json!({"type": "view", "project": key, "thread": id}));
    d.act(|s, cx| s.remote_tick(cx));
    let thread = sent(&mut d, 1, "thread").last().unwrap()["thread"].clone();
    assert_eq!(thread["title"], "IMG_0001.png what's this?");
    let asked = thread["blocks"][0]["text"].as_str().unwrap().to_string();
    assert!(asked.starts_with("[IMG\\_0001.png](<chip:") && asked.contains(&format!("|@{}>)", shot.display())), "{asked}");
    assert!(asked.ends_with(" what's this?") && !asked.contains("secret"), "{asked}");

    // A phone that places its files: each goes where its mark is in the text.
    let placed = d.read(|s| {
        use super::composer_view::{Mentions, replace_file_mentions};
        let files = [("tok", "a.png"), ("forged", "b.txt")]
            .map(|(token, name)| super::remote::SentFile { token: token.into(), name: name.into() });
        replace_file_mentions(&s.remote_message(1, "compare \u{FFFC} with \u{FFFC} please", &files), Mentions::Names)
    });
    assert_eq!(placed, "compare a.png with  please");

    // A known phone comes back in without the secret; removed, it's turned away.
    d.act(|s, cx| s.remote_incoming(Incoming::Hello { conn: 2, device: "phone".into(), name: "Test phone".into(), secret: None }, cx));
    assert_eq!(sent(&mut d, 2, "welcome").len(), 1);
    d.act(|s, cx| s.remove_device("phone", cx));
    assert_eq!(sent(&mut d, 2, "rejected").len(), 1);
    d.act(|s, cx| s.remote_incoming(Incoming::Hello { conn: 3, device: "phone".into(), name: "Test phone".into(), secret: None }, cx));
    assert_eq!(sent(&mut d, 3, "rejected").len(), 1);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Files dragged from Finder onto the chat, its transcript or its composer,
/// go into the message as chips.
#[gpui::test]
fn drops_files_into_chat(cx: &mut TestAppContext) {
    use gpui::{ExternalPaths, FileDropEvent};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let composer = d.read(|s| s.composer.clone());
    let chat = d.cx.debug_bounds("chat").expect("the chat is drawn");
    let field = d.cx.debug_bounds("composer").expect("the composer is drawn");
    // The platform's paths can't be made here, so an empty drop stands in:
    // landing, it puts the caret in the composer.
    for at in [point(chat.center().x, chat.top() + px(40.)), field.center()] {
        d.cx.update(|window, cx| window.blur(cx));
        d.settle();
        d.cx.simulate_event(FileDropEvent::Entered { position: at, paths: ExternalPaths::default() });
        d.cx.simulate_event(FileDropEvent::Pending { position: at });
        d.cx.simulate_event(FileDropEvent::Submit { position: at });
        d.settle();
        assert!(d.cx.update(|window, cx| composer.read(cx).is_focused(window)), "a drop at {at:?} lands in the composer");
    }
    let ws = d.ws.clone();
    let util = project.join("src/util.rs");
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.insert_dropped_paths(&[util.clone()], window, cx)));
    d.settle();
    assert_eq!(d.cx.update(|_, cx| composer.read(cx).chips().len()), 1, "the dropped file is a chip");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ K lists the open tabs and the commands; typing narrows them, ↵ runs a
/// command, picking a tab shows it, and esc puts the panel away.
#[gpui::test]
fn launches_from_command_k(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let main = project.join("src/main.rs");
    let file = main.clone();
    d.act(move |s, cx| s.open(TabKind::File(file), cx));
    d.act(|s, cx| s.cycle(-1, cx));
    assert_eq!(d.active(), TabKind::Chat);

    d.keys("cmd-k");
    assert!(d.read(|s| s.launcher.open));
    // The open file comes first with nothing typed: ↵ shows it.
    d.keys("enter");
    assert!(d.read(|s| !s.launcher.open));
    assert_eq!(d.active(), TabKind::File(main));

    // Typing ranks the commands: "oterm" runs Open Terminal.
    d.keys("cmd-k o t e r m enter");
    assert!(d.read(|s| !s.launcher.open));
    assert!(matches!(d.active(), TabKind::Terminal(_)), "{:?}", d.active());

    // From a terminal: off the Mac, Ctrl K is the shell's and Ctrl Shift K opens it.
    d.keys(if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-shift-k" });
    assert!(d.read(|s| s.launcher.open));
    d.keys("escape");
    assert!(d.read(|s| !s.launcher.open));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘T searches the project's symbols through its server; ⌘R the open file's.
#[gpui::test]
fn finds_symbols_from_command_k(cx: &mut TestAppContext) {
    let env = crate::agent::shell_path();
    if crate::lsp::which("rust-analyzer", env.as_deref()).filter(|p| !crate::lsp::proxy_missing(p)).is_none() {
        eprintln!("rust-analyzer isn't installed; skipping");
        return;
    }
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let main_rs = project.join("src/main.rs");
    let util_rs = project.join("src/util.rs");
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    d.wait("rust-analyzer to be ready", 240, |d| d.read(|s| s.lsp_badge(&main_rs).is_some_and(|b| b.text == "rust-analyzer")));

    // `#` and a name: the server's finds, ↵ goes to the one picked.
    // Keys go where focus is: the workspace's own, as after a click on the file.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.read(cx).focus.clone().focus(window, cx));
    d.keys("cmd-t");
    assert!(d.read(|s| s.launcher.open));
    assert_eq!(d.cx.update(|_, cx| ws.read(cx).launcher.input.read(cx).value().to_string()), "#");
    d.keys("t w i c e");
    let names = |d: &mut Driver| d.read(|s| s.launcher.symbols.found.iter().map(|f| f.name.clone()).collect::<Vec<_>>());
    d.wait("`twice` among the project's symbols", 120, |d| {
        d.cx.executor().advance_clock(super::launcher::SYMBOL_DELAY + Duration::from_millis(50));
        if names(d).iter().any(|n| n == "twice") {
            return true;
        }
        // Still indexing: ask again.
        d.act(|s, cx| {
            s.launcher.symbols = Default::default();
            s.refresh_symbols(cx);
        });
        std::thread::sleep(Duration::from_millis(300));
        false
    });
    d.keys("enter");
    assert!(d.read(|s| !s.launcher.open));
    assert_eq!(d.active(), TabKind::File(util_rs.clone()));
    assert_eq!(d.picked(), Some(("twice".into(), 1)));

    // `@` lists the file's own symbols, in order.
    d.keys("cmd-r");
    d.wait("util.rs's symbols", 60, |d| !names(d).is_empty());
    assert_eq!(names(&mut d), vec!["twice".to_string()]);
    // The row spans the panel, inset alike on both sides.
    let (panel, row) = (d.cx.debug_bounds("launcher").unwrap(), d.cx.debug_bounds("launcher-symbol:0").unwrap());
    let (left, right) = (row.left() - panel.left(), panel.right() - row.right());
    assert!(left > px(2.) && (left - right).abs() < px(1.), "row inset {left:?} left, {right:?} right");

    // A file with thousands of symbols draws only the rows in view, and the
    // selection brings its row into view.
    d.act(|s, cx| {
        let one = s.launcher.symbols.found[0].clone();
        let many = (0..5000).map(|i| super::launcher::Found { name: format!("sym{i}"), ..one.clone() }).collect();
        s.launcher.symbols.found = std::rc::Rc::new(many);
        s.rank_symbols(cx);
    });
    assert_eq!(d.read(|s| s.launcher.symbols.shown.len()), 5000);
    assert!(d.cx.debug_bounds("launcher-symbol:0").is_some());
    assert!(d.cx.debug_bounds("launcher-symbol:40").is_none(), "rows out of view aren't drawn");
    d.keys("up");
    assert_eq!(d.read(|s| s.launcher.selected), 4999);
    assert!(d.cx.debug_bounds("launcher-symbol:4999").is_some(), "the last row scrolled into view");
    assert!(d.cx.debug_bounds("launcher-symbol:2500").is_none());
    d.keys("escape");
    assert!(d.read(|s| !s.launcher.open));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Closing ⌘K or the find bar gives the keys back to what had them.
#[gpui::test]
fn panels_give_focus_back(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let ws = d.ws.clone();
    let composer_focused = |d: &mut Driver| d.cx.update(|window, cx| gpui::Focusable::focus_handle(ws.read(cx).composer.read(cx), cx).is_focused(window));
    d.cx.update(|window, cx| ws.read(cx).composer.clone().update(cx, |c, cx| c.focus(window, cx)));
    d.settle();
    assert!(composer_focused(&mut d));
    for (open, close) in [("cmd-k", "escape"), ("cmd-f", "escape")] {
        d.keys(open);
        assert!(!composer_focused(&mut d), "{open} takes the keys");
        d.keys(close);
        assert!(composer_focused(&mut d), "closing what {open} opened gives them back");
    }
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Hovering "N threads working" lists the busy threads, the one waiting on
/// the user first; the list stays while the pointer is in it, a click goes to
/// a thread, and moving away closes it after a moment.
#[gpui::test]
fn working_threads_list_on_hover(cx: &mut TestAppContext) {
    use crate::model::ThreadState;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let mut ids = Vec::new();
    for (title, state, began) in [("busy", ThreadState::Running, 1_000), ("asking", ThreadState::Waiting, 2_000)] {
        d.act(|s, cx| {
            s.next_thread += 1;
            let mut t = crate::model::Thread::new(s.next_thread, 0);
            t.title = title.into();
            t.state = state;
            t.turn_began = Some(began);
            ids.push(t.id);
            s.projects[s.project].threads.push(t);
            cx.notify();
        });
    }
    d.settle();
    let trigger = d.cx.debug_bounds("working-threads").expect("the working item is drawn");
    d.cx.simulate_mouse_move(trigger.center(), None, Modifiers::none());
    d.settle();
    assert!(!d.read(|s| s.working.open), "passing over doesn't open it at once");
    d.cx.executor().advance_clock(super::working::OPEN_DELAY + Duration::from_millis(50));
    d.settle();
    assert!(d.read(|s| s.working.open), "resting on it opens the list");
    let pop = d.cx.debug_bounds("working-popover").expect("the list is drawn");
    assert!(pop.bottom() <= trigger.top(), "it opens above the status bar");
    let busy = d.cx.debug_bounds(format!("working-thread-{}", ids[0]).leak()).expect("the running thread is listed");
    let asking = d.cx.debug_bounds(format!("working-thread-{}", ids[1]).leak()).expect("the waiting thread is listed");
    assert!(asking.top() < busy.top(), "waiting threads come first");

    // Into the list: it stays.
    d.cx.simulate_mouse_move(busy.center(), None, Modifiers::none());
    d.settle();
    d.cx.executor().advance_clock(super::working::CLOSE_GRACE * 2);
    d.settle();
    assert!(d.read(|s| s.working.open), "the list stays with the pointer in it");

    // A click goes to the thread and closes the list.
    d.cx.simulate_click(busy.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.current_thread().map(|t| t.id)), Some(ids[0]));
    assert!(!d.read(|s| s.working.open), "picking a thread closes the list");

    // Open again, then move away: it closes after a moment. The item has
    // moved with the status bar's text for the thread now showing.
    let trigger = d.cx.debug_bounds("working-threads").unwrap();
    d.cx.simulate_mouse_move(trigger.center(), None, Modifiers::none());
    d.settle();
    d.cx.executor().advance_clock(super::working::OPEN_DELAY + Duration::from_millis(50));
    d.settle();
    assert!(d.read(|s| s.working.open));
    d.cx.simulate_mouse_move(point(px(200.), px(200.)), None, Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.working.open), "it waits for the pointer to come back");
    d.cx.executor().advance_clock(super::working::CLOSE_GRACE + Duration::from_millis(50));
    d.settle();
    assert!(!d.read(|s| s.working.open), "and then closes");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Dragging over a paragraph in the thread selects it, and ⌘ C copies it.
#[gpui::test]
fn copies_text_selected_in_the_thread(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.start_thread(cx);
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message { text: "Say something".into(), at: None, from: Default::default() }));
        thread.blocks.push(Block::Text("The lighthouse keeper woke.".into()));
    });
    d.settle();
    // A line selected in a diff first: the thread's selection comes after it.
    let main_rs = project.join("src/main.rs");
    d.act(|s, cx| s.open(TabKind::GitDiff(main_rs.clone(), false), cx));
    let diff = LineSource::GitDiff(main_rs.clone(), false);
    d.wait("the Git diff", 30, |d| d.read(|s| s.diff_sides(&diff).is_some()));
    let added = d.diff_row(&diff, LineKind::Add, "again");
    let at = d.point(added, 30);
    d.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    d.cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count: 3, first_mouse: false });
    d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.code_text_selected()).is_some());
    d.act(|s, cx| s.open(TabKind::Chat, cx));
    d.settle();
    let segment = d.read(|s| {
        let selection = s.selection.borrow();
        (0..4).find_map(|n| selection.bounds((1, n)).map(|b| ((1, n), b)))
    });
    let (_, bounds) = segment.expect("the paragraph is drawn");
    let y = bounds.center().y;
    let (from, to) = (point(bounds.left() + px(1.), y), point(bounds.right() - px(1.), y));
    d.cx.simulate_mouse_move(from, None, Modifiers::none());
    d.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    d.settle();
    let selected = d.read(|s| s.selection.borrow().text());
    assert!(selected.as_deref().is_some_and(|t| t.contains("lighthouse")), "selected: {selected:?}");
    d.keys("cmd-c");
    let copied = d.cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied, selected);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn deletes_threads_from_the_sidebar(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ask = |d: &mut Driver, id: usize| {
        let key = Box::leak(format!("thread:{id}").into_boxed_str());
        let at = d.cx.debug_bounds(key).expect("a sidebar thread").center();
        d.cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        d.cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        d.settle();
        let ws = d.ws.clone();
        assert!(d.cx.update(|window, cx| {
            let menu = ws.read(cx).popup.clone().unwrap();
            menu.update(cx, |m, cx| m.pick("Delete thread…", window, cx))
        }));
        d.settle();
        assert!(d.cx.has_pending_prompt());
    };
    let original = d.read(|s| s.current_thread().unwrap().id);
    d.act(|s, _| s.current_thread_mut().unwrap().notice("Keep this"));
    let other = add_thread(&mut d, "Other", vec![Block::User(Message::now("Delete this"))]);
    let row = row_of(&mut d, other);
    let (_, child) = ended_task(&mut d, row, "Hand-off", crate::task::TaskStatus::Completed, "done");
    show(&mut d, original);
    d.act(|s, cx| {
        s.open(TabKind::Thread(child), cx);
        s.open(TabKind::File(project.join("notes.go")), cx);
        s.save_now();
    });
    ask(&mut d, other);
    d.cx.simulate_prompt_answer("Cancel");
    d.settle();
    assert!(d.read(|s| s.thread_at(other).is_some()));
    ask(&mut d, other);
    d.cx.simulate_prompt_answer("Delete");
    d.settle();
    assert!(d.read(|s| s.thread_at(other).is_none() && s.thread_by_row_anywhere(child).is_none() && s.tasks.is_empty()));
    assert!(d.read(|s| !s.tabs.iter().any(|t| t.kind == TabKind::Thread(child))));
    assert_eq!(d.read(|s| s.current_thread().unwrap().id), original);
    assert_eq!(d.active(), TabKind::File(project.join("notes.go")));
    let mut d = boot(cx, &config);
    d.settle();
    assert_eq!(d.read(|s| s.current_project().threads.len()), 1);
    let last = d.read(|s| s.current_thread().unwrap().id);
    ask(&mut d, last);
    d.cx.simulate_prompt_answer("Delete");
    d.settle();
    assert!(d.read(|s| s.thread_at(last).is_none() && s.current_thread().unwrap().is_blank()));
    assert_eq!(d.active(), TabKind::Chat);
    assert!(project.join("notes.go").exists());
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn deleting_the_active_thread_closes_its_window_and_restores_the_next_draft(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let first = d.read(|s| s.current_thread().unwrap().id);
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.current_thread_mut().unwrap().notice("First");
            s.composer.update(cx, |c, cx| c.set_value("Unsent draft", window, cx));
            s.start_thread(cx);
        });
    });
    d.settle();
    let second = d.read(|s| s.current_thread().unwrap().id);
    let row = row_of(&mut d, second);
    d.act(|s, cx| {
        s.current_thread_mut().unwrap().notice("Second");
        s.open_thread_window(row, cx);
    });
    assert_eq!(d.read(|s| s.popouts.len()), 1);
    d.act(|s, cx| s.delete_thread(second, cx));
    assert!(d.read(|s| s.popouts.is_empty() && !s.live.contains(&second)));
    assert_eq!(d.read(|s| s.current_thread().unwrap().id), first);
    assert_eq!(d.cx.update(|_, cx| ws.read(cx).composer.read(cx).value().to_string()), "Unsent draft");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

// ── Thread tools ────────────────────────────────────────────────────────────

/// Put a thread with these blocks first in the open project, as a person's
/// thread would be, and say its in-memory id.
fn add_thread(d: &mut Driver, title: &str, blocks: Vec<crate::model::Block>) -> usize {
    let mut id = 0;
    d.act(|s, _| {
        s.next_thread += 1;
        id = s.next_thread;
        let mut t = crate::model::Thread::new(id, 0);
        t.title = title.to_string().into();
        t.blocks = blocks;
        t.state = crate::model::ThreadState::Done;
        s.projects[s.project].threads.insert(0, t);
    });
    id
}

/// What the app answers when the agent of the thread with in-memory id `from`
/// calls a thread tool, waiting up to `secs` for it.
fn call_threads(d: &mut Driver, from: usize, call: crate::thread_tool::ThreadCall, secs: u64) -> (bool, serde_json::Value) {
    let (tx, rx) = std::sync::mpsc::channel();
    d.act(|s, cx| s.on_thread_call(from, call, tx, cx));
    let start = Instant::now();
    loop {
        if let Ok(reply) = rx.try_recv() {
            let value = serde_json::from_str(&reply.text).unwrap_or(serde_json::Value::String(reply.text.clone()));
            return (!reply.error, value);
        }
        assert!(start.elapsed().as_secs() < secs, "no answer to the thread call");
        d.settle();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The saved id agents see for the thread with in-memory id `id`.
fn row_of(d: &mut Driver, id: usize) -> i64 {
    let mut row = 0;
    d.act(|s, _| row = s.row_id_of(id).expect("a thread"));
    row
}

#[gpui::test]
fn lists_searches_and_reads_threads(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{ReadView, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("find the bug")), Block::Text("found it in the parser".into())]);
    let beta = add_thread(&mut d, "Beta", vec![Block::User(Message::now("write docs"))]);
    let child = add_thread(&mut d, "Alpha's child", vec![Block::User(Message::now("review"))]);
    let alpha_row = row_of(&mut d, alpha);
    d.act(|s, _| {
        let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == child).unwrap();
        t.parent = Some(alpha_row);
        t.hidden = true;
    });
    let list = |children| ThreadCall::List { title_contains: None, statuses: Vec::new(), include_children: children, limit: 10, cursor: None };

    let (ok, listed) = call_threads(&mut d, alpha, list(false), 5);
    assert!(ok, "{listed}");
    let titles: Vec<&str> = listed["threads"].as_array().unwrap().iter().map(|t| t["title"].as_str().unwrap()).collect();
    assert!(titles.contains(&"Alpha") && titles.contains(&"Beta") && !titles.contains(&"Alpha's child"), "{titles:?}");
    assert_eq!(listed["currentThreadId"], alpha_row);
    let (_, all) = call_threads(&mut d, alpha, list(true), 5);
    let kid = all["threads"].as_array().unwrap().iter().find(|t| t["title"] == "Alpha's child").expect("the child, when asked for");
    assert_eq!(kid["parentThreadId"], alpha_row);
    assert_eq!(kid["status"], "finished");

    let (ok, found) = call_threads(&mut d, beta, ThreadCall::Search { query: "parser".into(), limit: 10 }, 5);
    assert!(ok, "{found}");
    let matches = found["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "{found}");
    assert_eq!(matches[0]["threadId"], alpha_row);
    assert_eq!(matches[0]["source"], "assistant");
    assert!(matches[0]["snippet"].as_str().unwrap().contains("parser"));

    let read = |view, limit| ThreadCall::Read { thread: alpha_row, view, before: None, after: None, limit, max_chars_per_item: 500, item: None, text_offset: None };
    let (ok, page) = call_threads(&mut d, beta, read(ReadView::Messages, 1), 5);
    assert!(ok, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["text"], "found it in the parser", "newest first");
    assert_eq!(page["hasMore"], true);
    let (_, brief) = call_threads(&mut d, beta, read(ReadView::Brief, 10), 5);
    assert!(brief["brief"].as_str().unwrap().contains("**User:** find the bug"), "{brief}");

    // A long message is cut, and the whole answer stays under the cap.
    let long = "word ".repeat(9_000);
    let big = add_thread(&mut d, "Big", vec![Block::Text(long.clone()), Block::Text(long.clone()), Block::Text(long)]);
    let big_row = row_of(&mut d, big);
    let (tx, rx) = std::sync::mpsc::channel();
    d.act(|s, cx| s.on_thread_call(beta, ThreadCall::Read { thread: big_row, view: ReadView::Messages, before: None, after: None, limit: 10, max_chars_per_item: 20_000, item: None, text_offset: None }, tx, cx));
    let reply = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(reply.text.len() <= crate::thread_tool::READ_MAX_BYTES, "{} bytes", reply.text.len());
    let page: serde_json::Value = serde_json::from_str(&reply.text).unwrap();
    assert_eq!(page["items"][0]["textTruncated"], true);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Mark a thread as mid-turn, as it is when its agent calls a tool.
fn mid_turn(d: &mut Driver, id: usize) {
    d.act(|s, _| s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id).unwrap().state = crate::model::ThreadState::Running);
}

#[gpui::test]
fn sends_to_a_thread_and_waits_for_its_reply(cx: &mut TestAppContext) {
    use crate::model::{Block, Message, Sender};
    use crate::thread_tool::{SendMode, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    let beta = add_thread(&mut d, "Beta", vec![Block::User(Message::now("docs"))]);
    let (alpha_row, beta_row) = (row_of(&mut d, alpha), row_of(&mut d, beta));
    mid_turn(&mut d, alpha);
    let (ok, sent) = call_threads(&mut d, alpha, ThreadCall::Send { thread: beta_row, message: "explain the parser".into(), mode: SendMode::Auto }, 5);
    assert!(ok, "{sent}");
    assert_eq!(sent["delivery"], "started");
    let from = d.read(|s| s.projects.iter().flat_map(|p| &p.threads).find(|t| t.id == beta).unwrap().blocks.iter().rev().find_map(|b| match b {
        Block::User(m) => Some(m.from.clone()),
        _ => None,
    }));
    assert_eq!(from, Some(Sender::Thread { id: alpha_row, title: "Alpha".into() }));
    let (ok, waited) = call_threads(&mut d, alpha, ThreadCall::Wait { thread: beta_row, timeout_ms: 45_000 }, 40);
    assert!(ok, "{waited}");
    assert_eq!(waited["timedOut"], false, "{waited}");
    assert_eq!(waited["status"], "finished");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn a_busy_thread_queues_and_steer_on_idle_is_refused(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{SendMode, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    let beta = add_thread(&mut d, "Beta", vec![Block::User(Message::now("docs"))]);
    let beta_row = row_of(&mut d, beta);
    mid_turn(&mut d, alpha);
    let (ok, why) = call_threads(&mut d, alpha, ThreadCall::Send { thread: beta_row, message: "go".into(), mode: SendMode::Steer }, 5);
    assert!(!ok && why.as_str().unwrap().contains("no running turn"), "{why}");
    mid_turn(&mut d, beta);
    let (ok, sent) = call_threads(&mut d, alpha, ThreadCall::Send { thread: beta_row, message: "after that".into(), mode: SendMode::Queue }, 5);
    assert!(ok, "{sent}");
    assert_eq!(sent["delivery"], "queued");
    assert_eq!(d.read(|s| s.projects.iter().flat_map(|p| &p.threads).find(|t| t.id == beta).unwrap().queued.len()), 1);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn sends_are_refused_where_they_should_be(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{SendMode, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    let beta = add_thread(&mut d, "Beta", vec![Block::User(Message::now("docs"))]);
    let (alpha_row, beta_row) = (row_of(&mut d, alpha), row_of(&mut d, beta));
    let send = |thread| ThreadCall::Send { thread, message: "hi".into(), mode: SendMode::Auto };
    // Not mid-turn: a stale session can't act.
    let (ok, why) = call_threads(&mut d, alpha, send(beta_row), 5);
    assert!(!ok && why.as_str().unwrap().contains("mid-turn"), "{why}");
    mid_turn(&mut d, alpha);
    let (ok, why) = call_threads(&mut d, alpha, send(alpha_row), 5);
    assert!(!ok && why.as_str().unwrap().contains("itself"), "{why}");
    let (ok, why) = call_threads(&mut d, alpha, send(999_999), 5);
    assert!(!ok && why.as_str().unwrap().contains("No thread"), "{why}");
    // A thread in another project isn't reachable.
    d.act(|s, _| {
        let mut other = crate::model::Project::chats();
        let mut t = crate::model::Thread::new(9_999, 0);
        t.blocks.push(Block::User(Message::now("elsewhere")));
        t.stored = Some(888_888);
        other.threads.push(t);
        s.projects.push(other);
    });
    let (ok, why) = call_threads(&mut d, alpha, send(888_888), 5);
    assert!(!ok && why.as_str().unwrap().contains("No thread"), "{why}");
    // A thread allowed to do more than the caller isn't touched.
    d.act(|s, _| s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == beta).unwrap().last_mode = Some("auto".into()));
    d.act(|s, _| s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == alpha).unwrap().last_mode = Some("ask".into()));
    let (ok, why) = call_threads(&mut d, alpha, send(beta_row), 5);
    assert!(!ok && why.as_str().unwrap().contains("more than"), "{why}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn a_wait_ends_when_its_thread_goes_away_or_times_out(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    let beta = add_thread(&mut d, "Beta", vec![Block::User(Message::now("docs"))]);
    let beta_row = row_of(&mut d, beta);
    mid_turn(&mut d, beta);
    let (ok, waited) = call_threads(&mut d, alpha, ThreadCall::Wait { thread: beta_row, timeout_ms: 1 }, 5);
    assert!(ok, "{waited}");
    assert_eq!(waited["timedOut"], true);
    // Removed while waited on: the wait ends at once, saying so.
    let (tx, rx) = std::sync::mpsc::channel();
    d.act(|s, cx| s.on_thread_call(alpha, ThreadCall::Wait { thread: beta_row, timeout_ms: 45_000 }, tx, cx));
    d.act(|s, cx| s.delete_thread(beta, cx));
    let start = Instant::now();
    let reply = loop {
        if let Ok(reply) = rx.try_recv() {
            break reply;
        }
        assert!(start.elapsed().as_secs() < 5, "the wait didn't notice its thread go");
        d.settle();
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(reply.error && reply.text.contains("no longer exists"), "{}", reply.text);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn interrupt_stops_the_turn(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    let beta = add_thread(&mut d, "Beta", vec![Block::User(Message::now("docs"))]);
    let beta_row = row_of(&mut d, beta);
    mid_turn(&mut d, alpha);
    let (ok, idle) = call_threads(&mut d, alpha, ThreadCall::Interrupt { thread: beta_row, stop: false }, 5);
    assert!(ok, "{idle}");
    assert_eq!(idle["status"], "no_active_run");
    mid_turn(&mut d, beta);
    d.act(|s, _| s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == beta).unwrap().submit("later", "later".into(), false));
    let (ok, stopped) = call_threads(&mut d, alpha, ThreadCall::Interrupt { thread: beta_row, stop: true }, 5);
    assert!(ok, "{stopped}");
    assert_eq!(stopped["status"], "interrupt_requested");
    assert_eq!(d.read(|s| s.projects.iter().flat_map(|p| &p.threads).find(|t| t.id == beta).unwrap().queued.len()), 0, "stop holds back what was queued");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// An OpenAI thread in a project builds: it reads a file for the model and
/// makes the edit with nothing to click, shows the change on its card, and
/// asks only when one of the person's rules says to. A question is answered
/// from the keyboard as from the mouse, Plan changes nothing, the composer
/// carries no usage chip or approval notice, and all of it is kept with the
/// thread.
#[gpui::test]
fn an_openai_thread_builds_without_a_click_and_asks_only_when_a_rule_says_to(cx: &mut TestAppContext) {
    use crate::agent::{Role, Status};
    use crate::chatgpt::testing::{self, Fixture, call, message, output_stream};
    use crate::model::{Block, ThreadState, tools};
    use crate::native_tools::permission::{Effect, Rule, Store};
    use serde_json::json;
    const MATH: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n";
    const RESPONSES: &str = "/v1/responses";
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let math = project.join("src/math.rs");
    std::fs::write(&math, MATH).unwrap();
    // OpenAI's part is played on this machine: an account signed in on its plan, and a model that fixes the sign.
    let openai = testing::block_on(Fixture::start());
    let (service, _secrets, _accounts) = testing::block_on(openai.signed_in("e2e-build"));
    openai.answer("POST", RESPONSES, |request| {
        let body = request.json();
        let input = body["input"].as_array().unwrap();
        let said = input.iter().rposition(|item| item["role"] == "user").unwrap();
        let done: Vec<serde_json::Value> =
            input[said + 1..].iter().filter(|item| item["type"] == "function_call_output").map(|item| serde_json::from_str(item["output"].as_str().unwrap()).unwrap()).collect();
        match done.len() {
            0 => output_stream(&[call("read", "read_file", json!({"root": null, "path": "src/math.rs", "start_line": null, "line_count": null}))]),
            1 => {
                let edit = json!({"root": null, "path": "src/math.rs", "expected_revision": done[0]["revision"], "old_text": "a - b", "new_text": "a + b"});
                output_stream(&[message("I'll fix the sign."), call("edit", "edit_file", edit)])
            }
            _ => output_stream(&[message(&format!("The edit came back {}.", done[1]["status"].as_str().unwrap()))]),
        }
    });

    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    let say = |d: &mut Driver, text: &str| {
        d.cx.update(|window, cx| {
            ws.update(cx, |s, cx| {
                s.composer.update(cx, |c, cx| c.set_value(text, window, cx));
                s.submit(&super::Submit, window, cx);
            })
        });
    };
    // The person's rules, as the app keeps them: none yet, so Chat's defaults.
    let rules = Store::memory();
    let (signed_in, kept) = (service.clone(), rules.clone());
    d.act(move |s, _| {
        s.chatgpt = signed_in;
        s.permissions = kept;
    });
    d.cx.dispatch_action(super::NewThread);
    d.settle();
    d.act(|s, cx| s.set_agent(1, cx));
    d.wait("the OpenAI session", 10, |d| d.read(|s| s.current_thread().is_some_and(|t| t.ready && t.settings.iter().any(|x| x.role == Role::Model))));
    let mode = |d: &mut Driver| d.read(|s| s.current_thread().unwrap().settings.iter().find(|x| x.role == Role::Mode).cloned());
    let offered = mode(&mut d).unwrap();
    assert_eq!(offered.current, "build", "a new thread in a project builds");
    assert_eq!(offered.choices.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Build", "Plan"], "and there are exactly two modes");
    assert_eq!(d.read(|s| s.agent_name(s.current_thread().unwrap()).to_string()), "OpenAI");
    // A connected account that is working has nothing beside the picker: no plan chip, no notice, no usage link.
    for gone in ["chatgpt-chip-plan", "chatgpt-chip-mode-build", "chatgpt-chip-mode-code", "chatgpt-chip-usage", "chatgpt-chip-sign-in", "chatgpt-chip-trouble"] {
        assert!(d.cx.debug_bounds(gone).is_none(), "{gone}");
    }

    // What is waiting to be answered: its id, what it asks, the call it is about, and the answers on offer.
    let asked = |d: &mut Driver| {
        d.read(|s| {
            s.current_thread().unwrap().blocks.iter().rev().find_map(|b| match b {
                Block::Permission(p) if p.chosen.is_none() => Some((p.id, p.title.clone(), p.tool.clone(), p.answers.iter().map(|a| a.name.clone()).collect::<Vec<_>>())),
                _ => None,
            })
        })
    };
    let questions = |d: &mut Driver| d.read(|s| s.current_thread().unwrap().blocks.iter().filter(|b| matches!(b, Block::Permission(_))).count());
    let edit_card = |d: &mut Driver| {
        d.read(|s| tools(&s.current_thread().unwrap().blocks).into_iter().rev().find(|t| t.id == "edit").map(|t| (t.title.clone(), t.status, t.diffs.clone())))
    };
    let last_said = |d: &mut Driver| {
        d.read(|s| s.current_thread().unwrap().blocks.iter().rev().find_map(|b| if let Block::Text(text) = b { Some(text.to_string()) } else { None }).unwrap_or_default())
    };
    let done = |d: &mut Driver| d.read(|s| s.current_thread().is_some_and(|t| t.state == ThreadState::Done));

    // Asked for a fix, it reads the file and makes the edit. Nothing is asked: not before the first
    // message, not before the read, not before the write.
    say(&mut d, "Fix add");
    d.wait("the turn to finish", 20, |d| done(d) && last_said(d).starts_with("The edit came back"));
    assert_eq!(std::fs::read_to_string(&math).unwrap(), MATH.replace("a - b", "a + b"), "the edit was made");
    assert_eq!((last_said(&mut d).as_str(), questions(&mut d)), ("The edit came back ok.", 0));
    let (card_title, status, diffs) = edit_card(&mut d).unwrap();
    assert_eq!((card_title.as_str(), status, diffs.len()), ("Edit src/math.rs", Status::Done, 1), "and its card shows what changed");
    assert_eq!((diffs[0].path.as_path(), diffs[0].old.as_deref(), diffs[0].new.as_str()), (math.as_path(), Some(MATH), MATH.replace("a - b", "a + b").as_str()));
    let read = d.read(|s| tools(&s.current_thread().unwrap().blocks).into_iter().find(|t| t.id == "read").map(|t| (t.title.clone(), t.status)));
    assert_eq!(read, Some(("Read src/math.rs".to_string(), Status::Done)));

    // The change can be taken back from its card: the file is as it was, and the thread says so.
    let undo = d.cx.debug_bounds("undo-edit").expect("an Undo on the applied edit's card");
    // The button sits at the row's right end.
    d.cx.simulate_click(point(undo.right() - px(16.), undo.center().y), Modifiers::none());
    d.settle();
    assert_eq!(std::fs::read_to_string(&math).unwrap(), MATH, "undone");
    let noticed = d.read(|s| s.current_thread().unwrap().blocks.iter().rev().find_map(|b| if let Block::Notice(n) = b { Some(n.clone()) } else { None }));
    assert!(noticed.is_some_and(|n| n.starts_with("Undid “Edit src/math.rs”: 1 file put back")));
    // The card now reads as undone, so it offers no Undo (GPUI keeps old frames' debug bounds, so this is read from the thread).
    let card = d.read(|s| crate::model::tools(&s.current_thread().unwrap().blocks).into_iter().find(|t| t.id == "edit").map(|t| t.output.clone()));
    assert_eq!(card.as_deref(), Some(crate::native_tools::UNDONE));
    // And asked again, it changes nothing: the file is no longer as the edit left it.
    let thread_id = d.read(|s| s.current_thread().unwrap().id);
    d.act(move |s, cx| s.undo_change(thread_id, "edit", cx));
    assert_eq!(std::fs::read_to_string(&math).unwrap(), MATH);
    let noticed = d.read(|s| s.current_thread().unwrap().blocks.iter().rev().find_map(|b| if let Block::Notice(n) = b { Some(n.clone()) } else { None }));
    assert!(noticed.is_some_and(|n| n.contains("Couldn't undo") && n.contains("has changed since")));

    // The person adds a rule: ask before any edit. Now the same request waits, with the whole change on its card.
    rules.set_rules(None, vec![Rule::new("edit", "*", Effect::Ask)]);
    std::fs::write(&math, MATH).unwrap();
    say(&mut d, "Fix add again");
    d.wait("the edit to be asked about", 20, |d| asked(d).is_some_and(|(_, _, tool, _)| tool == "edit"));
    let (_, title, _, answers) = asked(&mut d).unwrap();
    assert_eq!(title, "Change `src/math.rs`? “Allow always” saves edit `src/math.rs` for this project.");
    assert_eq!(answers, ["Allow once", "Allow always", "Reject"]);
    let (_, status, diffs) = edit_card(&mut d).unwrap();
    assert_eq!((status, diffs.len()), (Status::Pending, 1));
    assert_eq!(std::fs::read_to_string(&math).unwrap(), MATH, "nothing is written while the question stands");
    assert!(d.read(|s| s.current_thread().unwrap().state == ThreadState::Waiting));
    // No, from the keyboard: nothing changes, and as in OpenCode the no ends the turn.
    d.cx.dispatch_action(super::DeclineOrStop);
    d.wait("the declined turn to end", 20, |d| d.read(|s| !s.current_thread().unwrap().state.busy()));
    assert_eq!(std::fs::read_to_string(&math).unwrap(), MATH);
    assert_eq!(edit_card(&mut d).unwrap().1, Status::Failed, "a declined edit doesn't read as applied");

    // Asked again and told yes, with the mouse, on the button the question offers.
    say(&mut d, "Go on then");
    d.wait("the edit to be asked about again", 20, |d| asked(d).is_some_and(|(_, _, tool, _)| tool == "edit"));
    let thread = d.read(|s| s.current_thread().unwrap().id);
    let button: &'static str = Box::leak(format!("permission-allow-{thread}").into_boxed_str());
    let allow = d.cx.debug_bounds(button).expect("the question's first answer is a button to say yes with");
    d.cx.simulate_click(allow.center(), Modifiers::none());
    d.wait("the allowed turn to finish", 20, |d| done(d) && last_said(d) == "The edit came back ok.");
    assert_eq!(std::fs::read_to_string(&math).unwrap(), MATH.replace("a - b", "a + b"), "what was shown is what was written");
    // And yes for good, from the keyboard's "approve": the first answer is once, so nothing is saved by it.
    assert!(rules.saved().projects.is_empty(), "once is once");

    // Switched to Plan: the same thread, the same request, and nothing changes or is asked.
    rules.set_rules(None, Vec::new());
    std::fs::write(&math, MATH).unwrap();
    d.act(|s, cx| s.set_setting("mode".into(), "plan".into(), cx));
    d.wait("the mode to change", 5, |d| mode(d).is_some_and(|m| m.current == "plan"));
    let before = questions(&mut d);
    say(&mut d, "Fix add in plan");
    d.wait("the plan's reply", 20, |d| done(d) && last_said(d) == "The edit came back denied.");
    assert_eq!((std::fs::read_to_string(&math).unwrap().as_str(), questions(&mut d)), (MATH, before));
    let sent = openai.last("POST", RESPONSES).json();
    assert!(sent["instructions"].as_str().unwrap().contains("Plan mode"));
    let offered: Vec<&str> = sent["tools"][0]["tools"].as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
    // As in OpenCode, Plan's edit tools stay on offer for its plans folder, and its rules refuse edits elsewhere.
    assert!(offered.contains(&"read_file") && offered.contains(&"edit_file"), "{offered:?}");
    let plans = sent["instructions"].as_str().unwrap();
    assert!(plans.contains("write them only in the `plans` root"), "{plans}");
    assert!(sent["input"].as_array().unwrap().len() > 10, "the thread's earlier turns go along: switching modes keeps the thread");

    // The thread keeps its mode and its session, and the app's own database holds what was sent and came back.
    let (session, picks) = d.read(|s| {
        let t = s.current_thread().unwrap();
        (t.session_id.clone().unwrap(), t.current_picks())
    });
    assert!(picks.contains(&("mode".to_string(), "plan".to_string())), "{picks:?}");
    std::thread::sleep(std::time::Duration::from_millis(200));
    let kept = d.read(|s| s.store.as_ref().unwrap().chatgpt_history().load(&session).unwrap());
    assert_eq!(kept.profile, service.active_profile().map(|p| p.id));
    let calls: Vec<String> = kept.items.iter().filter_map(|item| item.call()).map(|call| call.name).collect();
    assert_eq!(calls, ["read_file", "edit_file"].repeat(4));
    let results = kept.items.iter().filter(|item| matches!(item, crate::chatgpt::Item::Result { .. })).count();
    assert_eq!(results, 8, "every call has its result on disk");
    drop(d);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// An OpenAI thread reaches the project's other threads through the app,
/// as every agent does: it can list them, and the app, not the model,
/// refuses to let a thread in Plan start one that builds.
#[gpui::test]
fn an_openai_thread_uses_the_apps_thread_tools_under_the_apps_rules(cx: &mut TestAppContext) {
    use crate::agent::Role;
    use crate::chatgpt::testing::{self, Fixture, call, message, output_stream};
    use crate::model::ThreadState;
    use serde_json::json;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let openai = testing::block_on(Fixture::start());
    let (service, _secrets, _accounts) = testing::block_on(openai.signed_in("e2e-threads"));
    openai.answer("POST", "/v1/responses", |request| {
        let body = request.json();
        let offered: Vec<String> = body["tools"][0]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
        let input = body["input"].as_array().unwrap();
        let said = input.iter().rposition(|item| item["role"] == "user").unwrap();
        let done: Vec<serde_json::Value> =
            input[said + 1..].iter().filter(|item| item["type"] == "function_call_output").map(|item| serde_json::from_str(item["output"].as_str().unwrap()).unwrap()).collect();
        match done.len() {
            0 => {
                assert!(offered.contains(&"thread_list".to_string()) && offered.contains(&"thread_launch".to_string()), "{offered:?}");
                output_stream(&[call("list", "thread_list", json!({"limit": 10}))])
            }
            1 => output_stream(&[call("launch", "thread_launch", json!({"message": "Implement it", "mode": "build"}))]),
            _ => output_stream(&[message(&format!("list={} launch={}: {}", done[0]["status"], done[1]["status"], done[1]["message"].as_str().unwrap_or("")))]),
        }
    });
    let mut d = boot(cx, &config);
    d.settle();
    let signed_in = service.clone();
    d.act(move |s, _| s.chatgpt = signed_in);
    d.cx.dispatch_action(super::NewThread);
    d.settle();
    d.act(|s, cx| s.set_agent(1, cx));
    d.wait("the OpenAI session", 10, |d| d.read(|s| s.current_thread().is_some_and(|t| t.ready && t.settings.iter().any(|x| x.role == Role::Model))));
    d.act(|s, cx| s.set_setting("mode".into(), "plan".into(), cx));
    d.wait("Plan", 5, |d| d.read(|s| s.setting(Role::Mode).is_some_and(|m| m.current == "plan")));
    let threads_before = d.read(|s| s.projects[s.project].threads.len());
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("Hand the implementation to another thread", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    let said = |d: &mut Driver| {
        d.read(|s| s.current_thread().unwrap().blocks.iter().rev().find_map(|b| if let crate::model::Block::Text(t) = b { Some(t.to_string()) } else { None }).unwrap_or_default())
    };
    d.wait("the turn", 30, |d| d.read(|s| s.current_thread().is_some_and(|t| t.state == ThreadState::Done)) && said(d).starts_with("list="));
    let said = said(&mut d);
    assert!(said.starts_with("list=\"ok\" launch=\"error\""), "{said}");
    assert!(said.contains("mode_escalation_denied") || said.contains("allow more than your own mode"), "the app's own refusal: {said}");
    assert_eq!(d.read(|s| s.projects[s.project].threads.len()), threads_before, "no thread was started");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The composer of an OpenAI thread reads `[OpenAI · model · effort] [Build]`
/// and nothing more, legible with a long model name in a narrow window and a
/// wide one. The effort slider opens and moves from the keyboard, and what it
/// shows is what the next request sends.
#[gpui::test]
fn the_composer_names_openai_its_model_and_effort_and_the_slider_works_from_the_keyboard(cx: &mut TestAppContext) {
    use crate::agent::Role;
    use crate::chatgpt::testing::{self, Fixture};
    use serde_json::json;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let openai = testing::block_on(Fixture::start());
    let (service, _secrets, _accounts) = testing::block_on(openai.signed_in("e2e-effort"));
    let levels = json!([{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}, {"effort": "xhigh"}]);
    openai.on(
        "GET",
        "/v1/models",
        testing::json(200, json!({"models": [
            {"slug": "gpt-long", "display_name": "GPT Extremely Long Model Name For Testing Truncation", "visibility": "list", "context_window": 200000,
             "supported_reasoning_levels": levels, "default_reasoning_level": "medium"},
        ]})),
    );
    let account = service.active_profile().unwrap().id;
    testing::block_on(service.models(&account, true)).unwrap();
    openai.on("POST", "/v1/responses", testing::reply_stream(&["Done."]));

    let mut d = boot(cx, &config);
    d.settle();
    let signed_in = service.clone();
    d.act(move |s, _| s.chatgpt = signed_in);
    d.cx.dispatch_action(super::NewThread);
    d.settle();
    d.act(|s, cx| s.set_agent(1, cx));
    d.wait("the OpenAI session", 10, |d| d.read(|s| s.current_thread().is_some_and(|t| t.ready && t.settings.iter().any(|x| x.role == Role::Effort))));
    let effort = |d: &mut Driver| d.read(|s| s.setting(Role::Effort).map(|e| (e.current.clone(), e.current_name().to_string())));
    assert_eq!(effort(&mut d), Some(("default".to_string(), "Default".to_string())));

    // Every control is on one line, inside the composer, each wide enough to read, from a narrow
    // window to a wide one. Narrower still, with the sidebars open, the model's name gives way and
    // nothing spills.
    for size in [gpui::size(px(1000.), px(700.)), gpui::size(px(1600.), px(1000.))] {
        d.cx.simulate_resize(size);
        d.settle();
        let composer = d.cx.debug_bounds("composer").expect("the composer");
        let pills: Vec<_> = ["attach-files", "mode-button", "model-button", "effort-button", "send"]
            .into_iter()
            .map(|id| (id, d.cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} at {size:?}"))))
            .collect();
        for (id, at) in &pills {
            assert!(at.left() >= composer.left() && at.right() <= composer.right(), "{id} {at:?} outside {composer:?} at {size:?}");
            assert!(at.size.width >= px(24.), "{id} is too narrow to read at {size:?}: {at:?}");
        }
        let row = pills[0].1.center().y;
        for (id, at) in &pills[1..] {
            assert!((at.center().y - row).abs() < px(4.), "{id} isn't on the controls' line at {size:?}: {pills:?} in {composer:?}");
        }
        // Left to right, as for every provider: the mode, then the model (with the provider's
        // mark) and its effort. There's no provider picker: the model picker lists them all.
        let x = |id: &str| pills.iter().find(|(name, _)| *name == id).unwrap().1.left();
        assert!(x("mode-button") < x("model-button") && x("model-button") < x("effort-button"));
        assert!(d.cx.debug_bounds("agent-button").is_none());
        for gone in ["chatgpt-chip-plan", "chatgpt-chip-usage", "chatgpt-chip-sign-in"] {
            assert!(d.cx.debug_bounds(gone).is_none(), "{gone}");
        }
    }
    d.cx.simulate_resize(gpui::size(px(760.), px(640.)));
    d.settle();
    let composer = d.cx.debug_bounds("composer").expect("the composer");
    for id in ["attach-files", "mode-button", "model-button", "effort-button", "send"] {
        let at = d.cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} when narrow"));
        assert!(at.left() >= composer.left() && at.right() <= composer.right() && at.bottom() <= composer.bottom(), "{id} {at:?} spills out of {composer:?}");
    }
    d.cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    d.settle();
    assert_eq!(d.read(|s| s.agent_name(s.current_thread().unwrap()).to_string()), "OpenAI");

    // ⌘⇧E opens the slider; → moves a stop at a time, End and Home go to the ends, ↩ closes it.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        let input = ws.read(cx).composer.clone();
        input.update(cx, |input, cx| input.focus(window, cx));
    });
    d.settle();
    d.keys("cmd-shift-e");
    assert!(d.read(|s| s.effort_open));
    d.keys("right right");
    assert_eq!(effort(&mut d).unwrap().0, "medium");
    d.keys("end");
    assert_eq!(effort(&mut d).unwrap(), ("xhigh".to_string(), "Extra high".to_string()));
    d.keys("left");
    assert_eq!(effort(&mut d).unwrap().0, "high");
    d.keys("enter");
    assert!(!d.read(|s| s.effort_open));
    let typed = d.cx.update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    assert_eq!(typed, "", "the keys moved the slider, not the caret, and typed nothing");
    d.wait("the pick to be said back", 5, |d| d.read(|s| s.current_thread().unwrap().settings.iter().any(|x| x.role == Role::Effort && x.current == "high")));
    // The composer shows it, and the next message sends it.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("Think about it", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    d.wait("the reply", 10, |d| d.read(|s| s.current_thread().is_some_and(|t| t.state == crate::model::ThreadState::Done)));
    assert_eq!(openai.last("POST", "/v1/responses").json()["reasoning"], json!({"effort": "high"}));
    // And it is what new threads in this project start on.
    let picks = d.read(|s| s.settings.project_picks.values().flat_map(|by| by.get("OpenAI").cloned()).next());
    assert!(picks.is_some_and(|p| p.contains(&("reasoning_effort".to_string(), "high".to_string()))));
    d.keys("cmd-shift-e");
    d.keys("home");
    assert_eq!(effort(&mut d).unwrap().0, "default");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Settings saved before the OpenAI provider existed gain it beside the agents already
/// there, which work as they did. A thread switched to it, with nobody signed
/// in, offers the sign-in by the composer; a message sent starts no process
/// and reaches no network, and the transcript gives the button rather than a
/// terminal command. Settings has the page it all lives on.
#[gpui::test]
fn an_openai_thread_offers_sign_in_beside_the_agents_that_were_there(cx: &mut TestAppContext) {
    use crate::model::{Block, ThreadState};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    let agents = d.read(|s| s.settings.agents.iter().map(|a| (a.name.clone(), a.is_chatgpt())).collect::<Vec<_>>());
    assert_eq!(agents, [("Mock".to_string(), false), ("OpenAI".to_string(), true)], "the saved agent keeps its place");
    let say = |d: &mut Driver, text: &str| {
        d.cx.update(|window, cx| {
            ws.update(cx, |s, cx| {
                s.composer.update(cx, |c, cx| c.set_value(text, window, cx));
                s.submit(&super::Submit, window, cx);
            })
        });
    };
    // The ACP agent answers as before, and has no sign-in chip.
    say(&mut d, "explain it");
    d.wait("the stand-in agent's reply", 60, |d| d.read(|s| s.current_thread().is_some_and(|t| t.state == ThreadState::Done)));
    assert!(d.read(|s| s.current_thread().unwrap().blocks.iter().any(|b| matches!(b, Block::Text(_)))));
    assert!(d.cx.debug_bounds("chatgpt-chip-sign-in").is_none());

    // A new thread on OpenAI: its session opens at once, with no model to pick and the sign-in offered.
    d.cx.dispatch_action(super::NewThread);
    d.settle();
    d.act(|s, cx| s.set_agent(1, cx));
    d.wait("the OpenAI session", 10, |d| d.read(|s| s.current_thread().is_some_and(|t| t.ready)));
    // A thread in a project has its modes to choose from whoever is signed in; the model comes with an account.
    let roles = d.read(|s| s.current_thread().unwrap().settings.iter().map(|x| x.role).collect::<Vec<_>>());
    assert_eq!(roles, [crate::agent::Role::Mode], "no model picker without a usable account");
    assert!(d.read(|s| s.current_thread().unwrap().session_id.as_deref().is_some_and(|id| id.starts_with("chatgpt-"))));
    assert!(d.cx.debug_bounds("chatgpt-chip-sign-in").is_some(), "the composer offers Continue with ChatGPT");

    say(&mut d, "Remember the word marigold");
    d.wait("the turn to end", 10, |d| d.read(|s| s.current_thread().is_some_and(|t| t.state == ThreadState::Failed)));
    let blocks = d.read(|s| {
        s.current_thread().unwrap().blocks.iter().map(|b| match b {
            Block::User(_) => "user",
            Block::SignIn { native: true, command: None, .. } => "sign in with ChatGPT",
            Block::TurnEnded { .. } => "ended",
            _ => "other",
        }).collect::<Vec<_>>()
    });
    assert_eq!(blocks, ["user", "sign in with ChatGPT", "ended"]);
    assert!(d.read(|s| s.current_thread().unwrap().problem.is_none()), "the session stays open to try again once signed in");
    assert!(d.read(|s| s.current_thread().unwrap().session.is_some()));

    // Settings has the OpenAI page, with the sign-in on it, and a page for the permission rules.
    d.act(|s, cx| {
        s.prefs_open = true;
        s.prefs_motion = s.prefs_motion.toward(true, 0);
        s.prefs_section = super::preferences::Section::ChatGpt;
        cx.notify();
    });
    d.wait("Settings to settle", 2, |d| d.read(|s| s.prefs_motion.finished()));
    assert!(d.cx.debug_bounds("pref-row:Continue with ChatGPT").is_some());
    assert!(d.cx.debug_bounds("pref-row:Sign in with ChatGPT").is_none());
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Settings → OpenAI draws the accounts from the accounts file alone: who is
/// signed in, which is in use, and what each needs. Nothing here reads a token.
#[gpui::test]
fn settings_list_the_openai_accounts(cx: &mut TestAppContext) {
    use crate::chatgpt::AccountStatus;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    // As two sign-ins would leave it: one in use on its plan, one signed out.
    let profile = |id: &str, email: &str, scopes: &[&str], link: &str| {
        serde_json::json!({
            "id": id, "client_id": format!("oaiapp_{id}"), "issuer": "https://auth.openai.com", "subject": format!("user-{id}"),
            "email": email, "scopes": scopes, "link": link,
        })
    };
    let accounts = serde_json::json!({
        "host_id": "urn:uuid:11111111-2222-4333-8444-555555555555",
        "active": "aaa",
        "profiles": [
            profile("aaa", "ada@example.com", &["openid", "chatgpt.tokens.use.direct"], "connected"),
            profile("bbb", "grace@example.com", &["openid", "chatgpt.tokens.use.direct"], "signed_out"),
            profile("ccc", "edsger@example.com", &["openid", "profile", "email"], "connected"),
        ],
    });
    std::fs::write(config.join("chatgpt.json"), accounts.to_string()).unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        // The app shares one service for its whole life; this one reads the file just written.
        s.chatgpt = std::sync::Arc::new(crate::chatgpt::Service::open());
        s.prefs_open = true;
        s.prefs_motion = s.prefs_motion.toward(true, 0);
        s.prefs_section = super::preferences::Section::ChatGpt;
        cx.notify();
    });
    d.wait("Settings to settle", 2, |d| d.read(|s| s.prefs_motion.finished()));
    let snapshot = d.read(|s| s.chatgpt.snapshot());
    let shown: Vec<_> = snapshot.accounts.iter().map(|a| (a.label.as_str(), a.status, a.active)).collect();
    assert_eq!(
        shown,
        [
            ("ada@example.com", AccountStatus::Connected, true),
            ("grace@example.com", AccountStatus::SignedOut, false),
            ("edsger@example.com", AccountStatus::PlanDisabled, false),
        ]
    );
    assert!(snapshot.signing_in.is_none());

    // The page drew: its sign-in row, then a row for each account, one under
    // the other, each inside the dialog and wide enough to read.
    let dialog = d.cx.debug_bounds("preferences-dialog").expect("the settings dialog");
    let top = d.cx.debug_bounds("pref-row:Continue with ChatGPT").expect("the sign-in row");
    let rows: Vec<_> = ["chatgpt-account-aaa", "chatgpt-account-bbb", "chatgpt-account-ccc"]
        .into_iter()
        .map(|row| d.cx.debug_bounds(row).expect("an account's row"))
        .collect();
    let mut above = top.bottom();
    for row in &rows {
        assert!(row.top() >= above, "rows don't overlap: {row:?} starts above {above:?}");
        assert!(row.left() >= dialog.left() && row.right() <= dialog.right(), "{row:?} is outside {dialog:?}");
        assert!(row.size.width > px(400.) && row.size.height > px(30.), "{row:?}");
        above = row.bottom();
    }
    assert!(rows[0].bottom() <= dialog.bottom(), "the account in use shows without scrolling");

    // Opening the page signed nobody in or out, and the accounts file is as it was: the same
    // registrations under the same ids, whatever the provider is called now.
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(config.join("chatgpt.json")).unwrap()).unwrap();
    assert_eq!(saved["host_id"], accounts["host_id"], "the host id is kept as it was");
    assert_eq!((&saved["active"], saved["profiles"].as_array().unwrap().len()), (&accounts["active"], 3));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Settings → MCP lists the servers configured for the project with where
/// each came from, starts them on request, and holds a repository's own
/// server back until it is approved.
#[gpui::test]
fn settings_list_mcp_servers_start_them_and_hold_a_repositorys_back(cx: &mut TestAppContext) {
    use crate::mcp::{
        State,
        config::{Own, Source},
    };
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    // Nowhere near the person's own servers: an empty home, and Chat's own list with a stand-in.
    let home = project.parent().unwrap().join("mcp-home");
    std::fs::create_dir_all(&home).unwrap();
    // SAFETY: tests that read settings from disk hold `E2E` while they do.
    unsafe { std::env::set_var("CHAT_MCP_HOME", &home) };
    let script = project.parent().unwrap().join("stand-in.pl");
    std::fs::write(&script, crate::mcp::client::tests_server()).unwrap();
    let own = serde_json::json!({"servers": {"stand-in": {"type": "stdio", "command": "perl", "args": [script.to_string_lossy()]}}});
    std::fs::write(config.join("mcp.json"), own.to_string()).unwrap();
    std::fs::write(project.join(".mcp.json"), serde_json::json!({"mcpServers": {"repo-tool": {"command": "./not-run"}}}).to_string()).unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.prefs_open = true;
        s.prefs_motion = s.prefs_motion.toward(true, 0);
        s.prefs_section = super::preferences::Section::Mcp;
        cx.notify();
    });
    d.wait("Settings to settle", 2, |d| d.read(|s| s.prefs_motion.finished()));
    assert!(d.cx.debug_bounds("mcp-server-stand-in").is_some() && d.cx.debug_bounds("mcp-server-repo-tool").is_some());
    let main = d.read(|s| s.mcp_project());
    let listed = crate::mcp::statuses(main.as_deref());
    let shown: Vec<(&str, Source, bool, bool)> = listed.iter().map(|(spec, running)| (spec.name.as_str(), spec.source, spec.needs_approval, running.is_some())).collect();
    assert_eq!(shown, [("stand-in", Source::Chat, false, false), ("repo-tool", Source::ProjectFile, true, false)], "looking starts nothing");
    // Started, the stand-in runs; the repository's server doesn't, until approved.
    crate::mcp::start(main.as_deref());
    d.wait("the stand-in to start", 20, |_| crate::mcp::statuses(main.as_deref()).iter().any(|(spec, running)| spec.name == "stand-in" && running.as_ref().is_some_and(|r| matches!(r.state(), State::Ready { .. }))));
    assert!(crate::mcp::statuses(main.as_deref()).iter().all(|(spec, running)| spec.name != "repo-tool" || running.is_none()));
    let approval = Own::approval(main.as_deref().unwrap(), "repo-tool");
    d.act(|s, cx| s.change_mcp(|own| own.approved.push(approval), cx));
    let after = crate::mcp::statuses(main.as_deref());
    assert!(after.iter().any(|(spec, _)| spec.name == "repo-tool" && spec.usable()), "approved for this project");
    assert!(Own::load().approved.iter().any(|a| a.ends_with("::repo-tool")));
    crate::mcp::registry().shutdown();
    unsafe { std::env::remove_var("CHAT_MCP_HOME") };
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Settings → Permissions shows the rules in the order they apply, takes a
/// new one, and lists what "Allow always" has saved for the project on show.
#[gpui::test]
fn settings_show_and_edit_the_permission_rules(cx: &mut TestAppContext) {
    use crate::native_tools::permission::{Effect, Rule, Store};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let rules = Store::memory();
    let kept = rules.clone();
    d.act(move |s, cx| {
        s.permissions = kept;
        s.prefs_open = true;
        s.prefs_motion = s.prefs_motion.toward(true, 0);
        s.prefs_section = super::preferences::Section::Permissions;
        cx.notify();
    });
    d.wait("Settings to settle", 2, |d| d.read(|s| s.prefs_motion.finished()));
    // OpenCode's defaults, and nothing else: four rows, none of them the person's.
    let shown = |d: &mut Driver| (0..12).take_while(|i| d.cx.debug_bounds(Box::leak(format!("perm-rule-{i}").into_boxed_str())).is_some()).count();
    assert_eq!(shown(&mut d), 4);
    assert!(d.cx.debug_bounds("perm-grant-0").is_none());

    // A rule written into the page's own controls is kept, for every project, after the defaults.
    d.cx.update(|window, cx| {
        d.ws.update(cx, |s, cx| {
            s.perm_action = "shell".into();
            s.perm_effect = Effect::Deny;
            s.perm_resource.update(cx, |input, cx| input.set_value("git push *", window, cx));
            s.commit_permission_rule(window, cx);
        })
    });
    d.settle();
    assert_eq!(rules.saved().rules, [Rule::new("shell", "git push *", Effect::Deny)]);
    assert_eq!(shown(&mut d), 5);
    // For the project on show: its own rules come last, and its saved approvals are listed to take back.
    let key = d.read(|s| s.projects[s.project].key());
    rules.grant(&key, &[("shell".into(), "cargo test *".into())]);
    d.cx.update(|window, cx| {
        d.ws.update(cx, |s, cx| {
            s.perm_scope = super::permissions_view::PermScope::Project;
            s.perm_action = "edit".into();
            s.perm_effect = Effect::Ask;
            s.perm_resource.update(cx, |input, cx| input.set_value("vendor/*", window, cx));
            s.commit_permission_rule(window, cx);
        })
    });
    d.settle();
    let saved = rules.saved();
    assert_eq!(saved.rules.len(), 1, "everyone's rules are as they were");
    assert_eq!(saved.projects[&key].rules, [Rule::new("edit", "vendor/*", Effect::Ask)]);
    assert_eq!(shown(&mut d), 6);
    assert!(d.cx.debug_bounds("perm-grant-0").is_some() && d.cx.debug_bounds("perm-grant-1").is_none());
    // The rules in force for a thread in that project are these, in this order.
    let policy = rules.policy(&key);
    assert_eq!((policy.evaluate("shell", "git push origin").0, policy.evaluate("edit", "vendor/x.rs").0, policy.evaluate("shell", "cargo test").0), (Effect::Deny, Effect::Ask, Effect::Allow));
    // Web search is asked about at the first search until it's turned on or off here; off denies it over every rule.
    assert_eq!(rules.websearch(), None);
    d.act(|s, cx| {
        s.prefs_page_scroll.scroll_to_bottom();
        cx.notify();
    });
    d.settle();
    let off = d.cx.debug_bounds("perm-websearch-2").expect("the web search choices");
    d.cx.simulate_click(off.center(), Modifiers::none());
    d.settle();
    assert_eq!(rules.websearch(), Some(false));
    assert!(rules.policy(&key).is_action_denied("websearch"));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[cfg(unix)]
/// An agent named `name` whose command is a file called `file`, so Chat takes
/// it for the adapter of that name, but which runs the stand-in agent.
fn stand_in(d: &mut Driver, project: &Path, name: &str, file: &str) -> usize {
    let bin = project.parent().unwrap().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join(file);
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    std::fs::write(&path, format!("#!/bin/sh\nexec python3 {mock} \"$@\"\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut at = 0;
    d.act(|s, _| {
        s.settings.agents.push(crate::agent::AgentSpec { name: name.into(), command: path.to_string_lossy().into(), args: Vec::new(), backend: Default::default() });
        at = s.settings.agents.len() - 1;
    });
    at
}

#[gpui::test]
fn opens_existing_claude_code_session_and_keeps_its_id(cx: &mut TestAppContext) {
    use crate::model::Block;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let claude = stand_in(&mut d, &project, "Claude Code", "claude-agent-acp");
    d.act(|s, _| s.settings.agents[claude].args = vec!["--saved-sessions".into(), project.to_string_lossy().into()]);
    let ws = d.ws.clone();
    let pick = |d: &mut Driver, title: &str| {
        d.cx.dispatch_action(super::OpenClaudeSessions);
        d.wait("the saved Claude Code session", 10, |d| {
            d.cx.update(|_, cx| ws.read(cx).popup.as_ref().is_some_and(|m| m.read(cx).labels(cx).0.contains(&title.to_owned())))
        });
        assert!(d.cx.update(|window, cx| {
            let menu = ws.read(cx).popup.as_ref().unwrap().clone();
            let items = menu.read(cx).labels(cx).0;
            assert!(items.iter().any(|item| item == "Nested Claude session"));
            assert!(!items.iter().any(|item| item == "Unrelated Claude session"));
            menu.update(cx, |m, cx| m.pick(title, window, cx))
        }));
        d.settle();
    };
    pick(&mut d, "Missing Claude session");
    d.wait("failed load to finish", 10, |d| d.read(|s| s.claude_session_open.is_none()));
    assert_eq!(d.read(|s| s.projects.len()), 2, "failure didn't create a project");

    pick(&mut d, "Existing Claude session");
    d.wait("the imported transcript", 10, |d| d.read(|s| {
        s.current_thread().is_some_and(|t| t.ready && t.session_id.as_deref() == Some("external"))
    }));
    let id = d.read(|s| s.current_thread().unwrap().id);
    assert_eq!(d.read(|s| s.current_project().path.clone()).as_deref(), Some(project.as_path()));
    d.read(|s| {
        let thread = s.current_thread().unwrap();
        assert!(thread.linked_session);
        let [Block::User(user), Block::Text(answer)] = thread.blocks.as_slice() else { panic!("expected the imported exchange") };
        assert_eq!(user.text.as_ref(), "Earlier question");
        assert_eq!(answer, "Earlier answer");
    });
    pick(&mut d, "Existing Claude session");
    assert_eq!(d.read(|s| s.current_thread().unwrap().id), id);
    assert_eq!(d.read(|s| s.current_project().threads.iter().filter(|t| t.linked_session).count()), 1);
    d.act(|s, cx| {
        s.save_now();
        let mut next_id = s.next_thread;
        let saved = s.store.as_ref().unwrap().load(s.current_project(), &s.settings.agents, s.settings.agent, &mut next_id);
        assert!(saved[0].linked_session);
        assert_eq!(saved[0].session_id.as_deref(), Some("external"));
        s.connect(s.project, s.thread, cx);
    });
    d.wait("the linked session to reconnect", 10, |d| d.read(|s| s.current_thread().unwrap().ready));
    assert_eq!(d.read(|s| s.current_thread().unwrap().blocks.len()), 2, "reconnect doesn't append the old transcript twice");
    d.cx.update(|window, cx| {
        let input = ws.read(cx).composer.clone();
        input.update(cx, |input, cx| {
            input.set_value("Continue", window, cx);
            input.focus(window, cx);
        });
    });
    d.keys("enter");
    d.wait("a reply from the original session", 10, |d| d.read(|s| {
        s.current_thread().unwrap().blocks.iter().any(|b| matches!(b, Block::Text(text) if text == "Resumed external"))
    }));
    d.cx.dispatch_action(super::ShowIntegrations);
    d.settle();
    d.read(|s| {
        assert!(s.side_open && s.side == super::Side::Integrations);
        let thread = s.current_thread().unwrap();
        let servers = thread.integrations.servers.as_ref().unwrap();
        assert_eq!(servers.iter().map(|server| (server.name.as_str(), server.status.as_str())).collect::<Vec<_>>(),
            [("docs", "connected"), ("search", "needs-auth")]);
        assert_eq!(thread.integrations.skills.as_deref().unwrap(), ["review", "outline"]);
        assert_eq!(thread.loaded_skills().into_iter().collect::<Vec<_>>(), ["review"]);
    });
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The thread saved as row `row`.
fn by_row<R>(d: &mut Driver, row: i64, f: impl FnOnce(&crate::model::Thread) -> R) -> R {
    d.read(|s| f(s.projects.iter().flat_map(|p| &p.threads).find(|t| t.stored == Some(row)).expect("a thread with that row")))
}

/// Wait up to `secs` for the thread saved as row `row` to satisfy `done`.
fn wait_row(d: &mut Driver, row: i64, secs: u64, done: impl Fn(&crate::model::Thread) -> bool) {
    let start = Instant::now();
    while !by_row(d, row, &done) {
        assert!(start.elapsed().as_secs() < secs, "the thread never got there");
        d.settle();
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[gpui::test]
fn launches_a_thread_in_the_sidebar(cx: &mut TestAppContext) {
    use crate::model::{Block, Message, Sender};
    use crate::thread_tool::{NewThread, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    let alpha_row = row_of(&mut d, alpha);
    mid_turn(&mut d, alpha);
    let launch = NewThread { title: Some("Docs".into()), message: Some("write docs".into()), ..Default::default() };
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Launch(launch), 5);
    assert!(ok, "{out}");
    let row = out["threadId"].as_i64().expect("the new thread's id");
    assert_ne!(row, alpha_row);
    let (title, hidden, agent, first) = by_row(&mut d, row, |t| {
        let first = t.blocks.iter().find_map(|b| match b {
            Block::User(m) => Some((m.text.to_string(), m.from.clone())),
            _ => None,
        });
        (t.title.to_string(), t.hidden, t.agent, first)
    });
    assert_eq!(title, "Docs");
    assert!(!hidden, "a launched thread shows in the sidebar");
    assert_eq!(agent, d.read(|s| s.projects[s.project].threads.iter().find(|t| t.id == alpha).unwrap().agent));
    assert_eq!(first, Some(("write docs".into(), Sender::Thread { id: alpha_row, title: "Alpha".into() })));
    assert!(d.read(|s| s.projects[s.project].threads.iter().any(|t| t.stored == Some(row))), "in Alpha's project");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn creates_several_threads_at_once(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{NewThread, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    mid_turn(&mut d, alpha);
    let titled = |t: &str| NewThread { title: Some(t.into()), message: Some(format!("work on {t}")), ..Default::default() };
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Create { threads: vec![titled("One"), titled("Two"), titled("Three")] }, 5);
    assert!(ok, "{out}");
    let rows: Vec<i64> = out["threads"].as_array().unwrap().iter().map(|t| t["threadId"].as_i64().unwrap()).collect();
    assert_eq!(rows.len(), 3);
    let titles: Vec<String> = rows.iter().map(|r| by_row(&mut d, *r, |t| t.title.to_string())).collect();
    assert_eq!(titles, ["One", "Two", "Three"]);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[cfg(unix)]
#[gpui::test]
fn a_launched_thread_on_another_agent_starts_on_its_picks(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{NewThread, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let claude = stand_in(&mut d, &project, "Claude Code", "claude-agent-acp");
    let codex = stand_in(&mut d, &project, "Codex", "codex-acp");
    d.act(|s, _| {
        let key = s.picks_key(s.project);
        s.settings.project_picks.entry(key).or_default().insert("Codex".into(), vec![("model".into(), "gpt-5".into())]);
    });
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    d.act(|s, _| {
        let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == alpha).unwrap();
        t.agent = claude;
        t.last_mode = Some("acceptEdits".into());
    });
    mid_turn(&mut d, alpha);
    let on_codex = |mode: Option<&str>| NewThread { title: Some("Review".into()), message: Some("review the parser".into()), agent: Some("codex".into()), mode: mode.map(Into::into), ..Default::default() };
    let (ok, why) = call_threads(&mut d, alpha, ThreadCall::Launch(on_codex(Some("full-access"))), 5);
    assert!(!ok && why.as_str().unwrap().contains("mode_escalation_denied"), "{why}");
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Launch(on_codex(None)), 5);
    assert!(ok, "{out}");
    let row = out["threadId"].as_i64().unwrap();
    let (agent, picks, mode) = by_row(&mut d, row, |t| (t.agent, t.picks.clone(), t.last_mode.clone()));
    assert_eq!(agent, codex);
    assert!(picks.contains(&("model".into(), "gpt-5".into())), "{picks:?}");
    assert_eq!(mode.as_deref(), Some("read-only"), "acceptEdits steps down to Codex's read-only");
    assert_eq!(out["mode"], "read-only");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn launch_with_brief_context_carries_the_callers_digest(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{Context, NewThread, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("find the bug")), Block::Text("found it in the parser".into())]);
    mid_turn(&mut d, alpha);
    let launch = NewThread { title: Some("Docs".into()), message: Some("write docs".into()), context: Context::Brief, ..Default::default() };
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Launch(launch), 5);
    assert!(ok, "{out}");
    let row = out["threadId"].as_i64().unwrap();
    // The stand-in agent says back what it was sent, a word at a time.
    let said = |t: &crate::model::Thread| t.blocks.iter().find_map(|b| match b {
        Block::Text(s) if s.contains("You said:") && s.contains("read the code first") => Some(s.to_string()),
        _ => None,
    });
    wait_row(&mut d, row, 30, |t| said(t).is_some());
    let reply = by_row(&mut d, row, said).unwrap();
    let at = |needle: &str| reply.find(needle).unwrap_or_else(|| panic!("{needle:?} not in {reply:?}"));
    assert!(at("[Chat: the agent in thread \"Alpha\"") < at("found it in the parser"));
    assert!(at("found it in the parser") < at("write docs"));
    let shown = by_row(&mut d, row, |t| t.blocks.iter().find_map(|b| if let Block::User(m) = b { Some(m.text.to_string()) } else { None }));
    assert_eq!(shown.as_deref(), Some("write docs"), "the person sees the message, not the digest");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[cfg(unix)]
#[gpui::test]
fn picks_for_created_threads_are_not_saved_to_codex(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{NewThread, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let claude = stand_in(&mut d, &project, "Claude Code", "claude-agent-acp");
    stand_in(&mut d, &project, "Codex", "codex-acp");
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    d.act(|s, _| {
        let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == alpha).unwrap();
        t.agent = claude;
        t.last_mode = Some("bypassPermissions".into());
    });
    mid_turn(&mut d, alpha);
    let before = d.read(|s| (s.settings.project_picks.clone(), s.settings.base_picks.clone()));
    let launch = NewThread { title: Some("Fix".into()), message: Some("explain the parser".into()), agent: Some("Codex".into()), mode: Some("auto".into()), ..Default::default() };
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Launch(launch), 5);
    assert!(ok, "{out}");
    let row = out["threadId"].as_i64().unwrap();
    let mode_now = |t: &crate::model::Thread| t.settings.iter().find(|s| s.role == crate::agent::Role::Mode).map(|s| s.current.clone());
    wait_row(&mut d, row, 30, |t| t.ready);
    assert_eq!(by_row(&mut d, row, mode_now).as_deref(), Some("auto"), "the asked-for mode is put on the session");
    wait_row(&mut d, row, 30, |t| !t.state.busy());
    let after = d.read(|s| (s.settings.project_picks.clone(), s.settings.base_picks.clone()));
    assert_eq!(before, after, "a created thread's picks aren't saved as anyone's defaults");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

// ── Hand-offs ───────────────────────────────────────────────────────────────

/// A Mock thread mid-turn in mode `ask`, ready to hand work off.
fn caller(d: &mut Driver, title: &str, blocks: Vec<crate::model::Block>) -> (usize, i64) {
    let id = add_thread(d, title, blocks);
    d.act(|s, _| s.projects[s.project].threads.iter_mut().find(|t| t.id == id).unwrap().last_mode = Some("ask".into()));
    mid_turn(d, id);
    let row = row_of(d, id);
    (id, row)
}

fn delegate(task: &str) -> crate::thread_tool::Delegate {
    crate::thread_tool::Delegate { task: task.into(), timeout_ms: crate::thread_tool::WAIT_DEFAULT_MS, ..Default::default() }
}

fn task_of(d: &mut Driver, id: i64) -> crate::task::Task {
    d.read(|s| s.tasks.iter().find(|t| t.id == id).cloned().expect("a task"))
}

#[gpui::test]
fn delegating_starts_a_hidden_child(cx: &mut TestAppContext) {
    use crate::thread_tool::{NEXT, Role, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", vec![crate::model::Block::User(crate::model::Message::now("plan it"))]);
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(crate::thread_tool::Delegate { role: Role::Review, ..delegate("review parser") }), 5);
    assert!(ok, "{out}");
    assert_eq!(out["status"], "running");
    assert_eq!(out["next"], NEXT);
    let child = out["childThreadId"].as_i64().unwrap();
    let task = out["taskId"].as_i64().unwrap();
    assert_eq!(task_of(&mut d, task).child, child);
    let (hidden, parent, root, title) = by_row(&mut d, child, |t| (t.hidden, t.parent, t.root, t.title.to_string()));
    assert_eq!((hidden, parent, root, title.as_str()), (true, Some(alpha_row), Some(alpha_row), "review parser"));
    let listed = d.read(|s| {
        let threads = &s.projects[s.project].threads;
        super::chrome::thread_order(threads, s.settings.thread_sort, chrono::Local::now()).iter().any(|(_, i)| threads[*i].stored == Some(child))
    });
    assert!(!listed, "a child stays out of the sidebar");
    // The stand-in agent says back what it was sent.
    let said = |t: &crate::model::Thread| t.blocks.iter().find_map(|b| match b {
        crate::model::Block::Text(s) if s.contains("You said:") && s.contains("read the code first") => Some(s.to_string()),
        _ => None,
    });
    wait_row(&mut d, child, 30, |t| said(t).is_some());
    let reply = by_row(&mut d, child, said).unwrap();
    let at = |needle: &str| reply.find(needle).unwrap_or_else(|| panic!("{needle:?} not in {reply:?}"));
    assert!(at("[Chat: the agent in thread \"Alpha\"") < at("Act as the review sub-agent for this task."));
    assert!(at("Act as the review sub-agent for this task.") < at("review parser"));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn a_long_task_title_is_cut_to_72_characters(cx: &mut TestAppContext) {
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", Vec::new());
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate(&"explain ".repeat(20))), 5);
    assert!(ok, "{out}");
    let title = by_row(&mut d, out["childThreadId"].as_i64().unwrap(), |t| t.title.to_string());
    assert_eq!(title.chars().count(), 72, "{title:?}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn task_status_reads_and_marks_the_result_delivered(cx: &mut TestAppContext) {
    use crate::task::{Delivery, TaskStatus};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", Vec::new());
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("explain the parser")), 5);
    assert!(ok, "{out}");
    let (task, child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    let start = Instant::now();
    while !task_of(&mut d, task).status.ended() {
        assert!(start.elapsed().as_secs() < 30, "the child never finished");
        d.settle();
        std::thread::sleep(Duration::from_millis(20));
    }
    let last = by_row(&mut d, child, |t| t.blocks.iter().rev().find_map(|b| if let crate::model::Block::Text(s) = b { Some(s.to_string()) } else { None }).unwrap());
    assert_eq!(task_of(&mut d, task).delivery, Delivery::Owed);
    let (ok, status) = call_threads(&mut d, alpha, ThreadCall::TaskStatus { task }, 5);
    assert!(ok, "{status}");
    assert_eq!(status["status"], "completed");
    assert_eq!(status["summary"].as_str(), Some(last.trim()));
    assert!(status.get("next").is_none(), "nothing to follow once it's done");
    let t = task_of(&mut d, task);
    assert_eq!((t.status, t.delivery), (TaskStatus::Completed, Delivery::Delivered));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn cancel_stops_the_child_and_drops_the_wake(cx: &mut TestAppContext) {
    use crate::task::{Delivery, TaskStatus};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", Vec::new());
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    let (task, child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    wait_row(&mut d, child, 30, |t| t.ready && t.state.busy());
    d.act(|s, _| {
        let t = s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.stored == Some(child)).unwrap();
        t.submit_from(crate::model::Sender::Person, "later", "later".into(), false);
        assert_eq!(t.queued.len(), 1, "queued behind the running turn");
    });
    let (ok, cancelled) = call_threads(&mut d, alpha, ThreadCall::TaskCancel { task, reason: None }, 5);
    assert!(ok, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled");
    let t = task_of(&mut d, task);
    assert_eq!((t.status, t.delivery), (TaskStatus::Cancelled, Delivery::Dropped));
    assert_eq!(by_row(&mut d, child, |t| t.queued.len()), 0);
    wait_row(&mut d, child, 30, |t| !t.state.busy());

    // A child the person has since given a broader mode is out of reach.
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    let (task, child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    wait_row(&mut d, child, 30, |t| t.ready);
    d.act(|s, _| {
        let t = s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.stored == Some(child)).unwrap();
        t.settings.iter_mut().find(|s| s.role == crate::agent::Role::Mode).unwrap().current = "auto".into();
    });
    let (ok, why) = call_threads(&mut d, alpha, ThreadCall::TaskCancel { task, reason: None }, 5);
    assert!(!ok && why.as_str().unwrap().contains("allows more than your mode"), "{why}");
    assert_eq!(task_of(&mut d, task).status, TaskStatus::Running);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn wait_mode_returns_the_result_or_falls_back_to_waking(cx: &mut TestAppContext) {
    use crate::task::Delivery;
    use crate::thread_tool::{Delegate, NEXT, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", Vec::new());
    let (ok, done) = call_threads(&mut d, alpha, ThreadCall::Delegate(Delegate { wait: true, timeout_ms: 45_000, ..delegate("explain the parser") }), 40);
    assert!(ok, "{done}");
    assert_eq!((done["status"].as_str(), done["waitTimedOut"].as_bool()), (Some("completed"), Some(false)), "{done}");
    assert!(!done["summary"].as_str().unwrap_or_default().is_empty());
    assert_eq!(task_of(&mut d, done["taskId"].as_i64().unwrap()).delivery, Delivery::Delivered, "the wait handed the result over");

    // A child that stops to ask the person ends the wait too.
    let (ok, asking) = call_threads(&mut d, alpha, ThreadCall::Delegate(Delegate { wait: true, timeout_ms: 45_000, ..delegate("review parser") }), 40);
    assert!(ok, "{asking}");
    assert_eq!(asking["status"], "waiting", "{asking}");
    assert!(asking["pendingApproval"].is_string(), "{asking}");

    let (ok, late) = call_threads(&mut d, alpha, ThreadCall::Delegate(Delegate { wait: true, timeout_ms: 1, ..delegate("explain the parser") }), 10);
    assert!(ok, "{late}");
    assert_eq!(late["waitTimedOut"], true, "{late}");
    assert_eq!(late["next"], NEXT);
    assert_eq!(task_of(&mut d, late["taskId"].as_i64().unwrap()).delivery, Delivery::Owed, "a timed-out wait leaves the wake owed");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

// ── Waking the parent ───────────────────────────────────────────────────────

/// What Chat itself sent the thread saved as row `row`.
fn from_chat(d: &mut Driver, row: i64) -> Vec<String> {
    by_row(d, row, |t| {
        t.blocks
            .iter()
            .filter_map(|b| match b {
                crate::model::Block::User(m) if m.from == crate::model::Sender::Chat => Some(m.text.to_string()),
                _ => None,
            })
            .collect()
    })
}

/// Set the thread with in-memory id `id` idle, as when its turn has ended.
fn idle(d: &mut Driver, id: usize) {
    d.act(|s, _| s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id).unwrap().state = crate::model::ThreadState::Done);
}

fn wait_task(d: &mut Driver, task: i64, secs: u64) {
    let start = Instant::now();
    while !task_of(d, task).status.ended() {
        assert!(start.elapsed().as_secs() < secs, "the task never ended");
        d.settle();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A task of `parent`'s that has already ended, as if its child had finished.
fn ended_task(d: &mut Driver, parent: i64, title: &str, status: crate::task::TaskStatus, result: &str) -> (i64, i64) {
    let child = add_thread(d, title, vec![crate::model::Block::User(crate::model::Message::now(title.to_owned()))]);
    let child_row = row_of(d, child);
    let mut id = 0;
    d.act(|s, _| {
        let t = s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == child).unwrap();
        (t.parent, t.root, t.hidden) = (Some(parent), Some(parent), true);
        id = s.tasks.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        s.tasks.push(crate::task::Task {
            id, parent, child: child_row, prompt: title.into(), role: Default::default(), status, result: Some(result.into()),
            delivery: crate::task::Delivery::Owed, created_at: 0, ended_at: Some(1),
        });
    });
    (id, child_row)
}

#[gpui::test]
fn a_finished_child_wakes_an_idle_parent(cx: &mut TestAppContext) {
    use crate::task::Delivery;
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(crate::thread_tool::Delegate { title: Some("review parser".into()), ..delegate("explain the parser") }), 5);
    let (task, child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    idle(&mut d, alpha);
    wait_task(&mut d, task, 30);
    d.settle();
    let reply = by_row(&mut d, child, |t| t.blocks.iter().rev().find_map(|b| if let crate::model::Block::Text(s) = b { Some(s.trim().to_owned()) } else { None }).unwrap());
    assert_eq!(from_chat(&mut d, alpha_row), [format!("Delegated task {task} (review parser) in child thread {child} [completed]:\n{reply}")]);
    assert_eq!(task_of(&mut d, task).delivery, Delivery::Delivered);
    assert!(by_row(&mut d, alpha_row, |t| t.state.busy()), "the parent's agent takes it up");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn a_busy_parent_gets_the_result_after_its_turn(cx: &mut TestAppContext) {
    use crate::task::Delivery;
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("explain the parser")), 5);
    let task = out["taskId"].as_i64().unwrap();
    wait_task(&mut d, task, 30);
    d.settle();
    assert!(from_chat(&mut d, alpha_row).is_empty(), "nothing lands mid-turn on an agent that can't be steered");
    assert_eq!(task_of(&mut d, task).delivery, Delivery::Owed);
    idle(&mut d, alpha);
    d.act(|s, cx| s.on_turn_end(alpha, cx));
    assert_eq!(from_chat(&mut d, alpha_row).len(), 1);
    assert_eq!(task_of(&mut d, task).delivery, Delivery::Delivered);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn children_finishing_together_arrive_as_one_message(cx: &mut TestAppContext) {
    use crate::task::TaskStatus;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    let (one, one_child) = ended_task(&mut d, alpha_row, "Docs", TaskStatus::Completed, "wrote the docs");
    let (two, two_child) = ended_task(&mut d, alpha_row, "Tests", TaskStatus::Completed, "added two tests");
    idle(&mut d, alpha);
    d.act(|s, cx| s.on_turn_end(alpha, cx));
    assert_eq!(
        from_chat(&mut d, alpha_row),
        [format!("Delegated task {one} (Docs) in child thread {one_child} [completed]:\nwrote the docs\n\nDelegated task {two} (Tests) in child thread {two_child} [completed]:\nadded two tests")]
    );
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn results_over_16kb_point_to_task_status(cx: &mut TestAppContext) {
    use crate::task::TaskStatus;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    let (one, _) = ended_task(&mut d, alpha_row, "Small", TaskStatus::Completed, "short");
    let (two, two_child) = ended_task(&mut d, alpha_row, "Big", TaskStatus::Completed, &"x".repeat(17_000));
    idle(&mut d, alpha);
    d.act(|s, cx| s.on_turn_end(alpha, cx));
    let sent = from_chat(&mut d, alpha_row);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains(&format!("Delegated task {one} (Small)")) && sent[0].contains("short"));
    assert!(sent[0].ends_with(&format!("Delegated task {two} (Big) in child thread {two_child} [completed]. Use task_status with taskId {two} to read the result.")), "{}", &sent[0][..200.min(sent[0].len())]);
    assert!(sent[0].len() < 16 * 1024);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn a_failed_or_stopped_child_says_so(cx: &mut TestAppContext) {
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("sign in first")), 5);
    let (failed, failed_child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    let (stopped, stopped_child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    wait_task(&mut d, failed, 30);
    wait_row(&mut d, stopped_child, 30, |t| t.state == crate::model::ThreadState::Waiting);
    d.act(|s, _| s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.stored == Some(stopped_child)).unwrap().send(crate::agent::Command::Cancel));
    wait_task(&mut d, stopped, 30);
    idle(&mut d, alpha);
    d.act(|s, cx| s.on_turn_end(alpha, cx));
    let sent = from_chat(&mut d, alpha_row).join("\n");
    assert!(sent.contains(&format!("in child thread {failed_child} [failed]:\n")), "{sent}");
    assert!(sent.contains("isn't signed in"), "the reason: {sent}");
    assert!(sent.contains(&format!("in child thread {stopped_child} [stopped]")), "{sent}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn an_unloaded_parent_is_woken(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::task::TaskStatus;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", vec![Block::User(Message::now("plan it")), Block::Text("planned".into())]);
    idle(&mut d, alpha);
    d.act(|s, _| s.save_now());
    // Put away, as a thread not looked at for a while is.
    d.act(|s, _| {
        let t = s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == alpha).unwrap();
        t.blocks.clear();
        t.unloaded = true;
    });
    ended_task(&mut d, alpha_row, "Docs", TaskStatus::Completed, "wrote the docs");
    d.act(|s, cx| s.deliver_owed(alpha_row, cx));
    let blocks = by_row(&mut d, alpha_row, |t| t.blocks.iter().filter(|b| matches!(b, Block::User(_) | Block::Text(_))).count());
    assert!(blocks >= 3, "its earlier turns are back, with the result after them ({blocks})");
    assert_eq!(from_chat(&mut d, alpha_row).len(), 1);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn owed_results_survive_a_restart(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::task::{Delivery, TaskStatus};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let (alpha_row, running, done);
    {
        let mut d = boot(cx, &config);
        d.settle();
        let (alpha, row) = caller(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
        alpha_row = row;
        idle(&mut d, alpha);
        (done, _) = ended_task(&mut d, row, "Docs", TaskStatus::Completed, "wrote the docs");
        let (cut, cut_child) = ended_task(&mut d, row, "Tests", TaskStatus::Running, "");
        running = cut;
        d.act(|s, _| {
            let k = s.tasks.iter_mut().find(|k| k.id == cut).unwrap();
            (k.result, k.ended_at) = (None, None);
            s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.stored == Some(cut_child)).unwrap().blocks.push(Block::Text("half way".into()));
            s.save_now();
        });
    }
    let mut d = boot(cx, &config);
    d.settle();
    let k = task_of(&mut d, running);
    assert_eq!((k.status, k.result.as_deref()), (TaskStatus::Stopped, Some("half way")), "cut off by quitting");
    let sent = from_chat(&mut d, alpha_row);
    assert_eq!(sent.len(), 1, "woken once, with both: {sent:?}");
    assert!(sent[0].contains("wrote the docs") && sent[0].contains("[stopped]"), "{}", sent[0]);
    assert_eq!((task_of(&mut d, done).delivery, task_of(&mut d, running).delivery), (Delivery::Delivered, Delivery::Delivered));
    d.act(|s, _| s.save_now());
    let saved = crate::store::Store::open().unwrap().load_tasks();
    assert!(saved.iter().all(|t| t.delivery == Delivery::Delivered), "not owed again next time: {saved:?}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

// ── What the person sees ────────────────────────────────────────────────────

#[gpui::test]
fn a_message_from_another_thread_shows_who_sent_it_and_opens_it(cx: &mut TestAppContext) {
    use crate::model::{Block, Message, Sender};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    let alpha_row = row_of(&mut d, alpha);
    let beta = add_thread(&mut d, "Beta", vec![Block::User(Message::from_now(Sender::Thread { id: alpha_row, title: "Alpha".into() }, "write the docs"))]);
    d.act(|s, cx| {
        let at = s.projects[s.project].threads.iter().position(|t| t.id == beta).unwrap();
        s.select_thread(at, cx);
    });
    d.settle();
    assert!(d.cx.debug_bounds("from-thread").is_some(), "a row says who sent it");
    let sender = d.read(|s| s.current_thread().map(|t| t.blocks.len()));
    assert_eq!(sender, Some(1));
    let open = d.cx.debug_bounds("open-sender").expect("an Open thread button");
    d.cx.simulate_click(open.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.current_thread().map(|t| t.id)), Some(alpha), "it opens the thread that sent it");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Show the thread with in-memory id `id` in the chat.
fn show(d: &mut Driver, id: usize) {
    d.act(|s, cx| {
        let at = s.projects[s.project].threads.iter().position(|t| t.id == id).unwrap();
        s.select_thread(at, cx);
    });
    d.settle();
}

#[gpui::test]
fn a_child_card_opens_the_child_beside_the_parent(cx: &mut TestAppContext) {
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", vec![crate::model::Block::User(crate::model::Message::now("plan it"))]);
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    let child = out["childThreadId"].as_i64().unwrap();
    show(&mut d, alpha);
    let card = d.cx.debug_bounds("child-card").expect("a card for the hand-off in the parent");
    d.cx.simulate_click(card.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.active(), TabKind::Thread(child), "the child opens in a tab");
    assert_eq!(d.read(|s| s.current_thread().map(|t| t.id)), Some(alpha), "the parent stays in the chat");
    assert!(d.cx.debug_bounds("child-composer").is_some(), "with a composer of its own");
    // ⌘-click shows the child in the chat instead.
    d.act(|s, _| s.active = 0);
    d.settle();
    let card = d.cx.debug_bounds("child-card").unwrap();
    d.cx.simulate_click(card.center(), Modifiers::command());
    d.settle();
    assert_eq!(d.read(|s| s.current_thread().and_then(|t| t.stored)), Some(child));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn typing_in_a_child_tab_sends_to_the_child(cx: &mut TestAppContext) {
    use crate::model::{Block, Sender};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", vec![Block::User(crate::model::Message::now("plan it"))]);
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("explain the parser")), 5);
    let (task, child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    wait_task(&mut d, task, 30);
    show(&mut d, alpha);
    let card = d.cx.debug_bounds("child-card").expect("a card for the hand-off");
    d.cx.simulate_click(card.center(), Modifiers::none());
    d.settle();
    let ws = d.ws.clone();
    let draft = |d: &mut Driver| d.cx.update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    let parent_draft = draft(&mut d);
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            let input = s.child_inputs.get(&child).expect("the child tab's composer").clone();
            input.update(cx, |i, cx| i.set_value("go on", window, cx));
            s.submit_child(child, window, cx);
        })
    });
    d.settle();
    let last = by_row(&mut d, child, |t| t.blocks.iter().rev().find_map(|b| if let Block::User(m) = b { Some((m.text.to_string(), m.from.clone())) } else { None }));
    assert_eq!(last, Some(("go on".to_string(), Sender::Person)));
    assert_eq!(draft(&mut d), parent_draft, "the parent's composer is untouched");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn a_childs_approval_shows_above_the_parents_composer(cx: &mut TestAppContext) {
    use crate::model::{Block, Message, ThreadState};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    let child = out["childThreadId"].as_i64().unwrap();
    wait_row(&mut d, child, 30, |t| t.state == ThreadState::Waiting);
    show(&mut d, alpha);
    assert!(d.cx.debug_bounds("child-approval").is_some(), "the child's request shows in the parent");
    let allow = d.cx.debug_bounds("child-allow").expect("a button to allow it");
    d.cx.simulate_click(allow.center(), Modifiers::none());
    d.settle();
    let chosen = by_row(&mut d, child, |t| t.blocks.iter().find_map(|b| if let Block::Permission(p) = b { p.chosen.clone() } else { None }));
    assert_eq!(chosen.as_deref(), Some("Allow"), "answered in the child");
    // (Drawn bounds outlive the frame that drew them, so the bar's going is
    // checked by what it's drawn from: the child no longer waits on anyone.)
    assert!(by_row(&mut d, child, |t| t.state != ThreadState::Waiting), "and nothing is left to ask the parent");

    // A question can't be answered from a bar: it opens the child.
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("a question for you")), 5);
    let asking = out["childThreadId"].as_i64().unwrap();
    wait_row(&mut d, asking, 30, |t| t.state == ThreadState::Waiting);
    d.settle();
    let open = d.cx.debug_bounds("open-child").expect("a button to open the asking child");
    d.cx.simulate_click(open.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.active(), TabKind::Thread(asking));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn a_parent_row_says_how_many_children_run(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review the lexer")), 5);
    d.settle();
    assert!(d.cx.debug_bounds("children-running-2").is_some(), "the parent's row says 2 running");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

// ── From the review ─────────────────────────────────────────────────────────

#[cfg(unix)]
/// A thread with no session is ranked by the mode it would reopen in: the one
/// in its picks. With nothing to go on, only a full-access caller may touch it.
#[gpui::test]
fn a_thread_without_a_session_is_ranked_by_the_mode_it_reopens_in(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{SendMode, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let claude = stand_in(&mut d, &project, "Claude Code", "claude-agent-acp");
    let codex = stand_in(&mut d, &project, "Codex", "codex-acp");
    let on = |d: &mut Driver, title: &str, agent: usize, picks: Vec<(String, String)>| {
        let id = add_thread(d, title, vec![Block::User(Message::now("earlier"))]);
        d.act(|s, _| {
            let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == id).unwrap();
            (t.agent, t.picks, t.last_mode) = (agent, picks, None);
        });
        row_of(d, id)
    };
    let deploy = on(&mut d, "Deploy", claude, vec![("model".into(), "default".into()), ("mode".into(), "bypassPermissions".into())]);
    let never = on(&mut d, "Never opened", codex, Vec::new());
    let careful = on(&mut d, "Careful", claude, vec![("mode".into(), "default".into())]);
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    d.act(|s, _| {
        let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == alpha).unwrap();
        (t.agent, t.last_mode) = (claude, Some("default".into()));
    });
    mid_turn(&mut d, alpha);
    let send = |thread| ThreadCall::Send { thread, message: "ship it".into(), mode: SendMode::Auto };
    let (ok, why) = call_threads(&mut d, alpha, send(deploy), 5);
    assert!(!ok && why.as_str().unwrap().contains("allows more than your mode"), "reopens in bypassPermissions: {why}");
    let (ok, why) = call_threads(&mut d, alpha, send(never), 5);
    assert!(!ok, "a thread whose mode nothing says is out of reach: {why}");
    let (ok, out) = call_threads(&mut d, alpha, send(careful), 5);
    assert!(ok, "{out}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[cfg(unix)]
/// A child whose agent doesn't offer the mode Chat chose for it never runs.
#[gpui::test]
fn a_child_whose_agent_lacks_its_mode_never_runs(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::task::TaskStatus;
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let claude = stand_in(&mut d, &project, "Claude Code", "claude-agent-acp");
    stand_in(&mut d, &project, "Codex", "codex-acp");
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    d.act(|s, _| {
        let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == alpha).unwrap();
        (t.agent, t.last_mode) = (claude, Some("acceptEdits".into()));
    });
    mid_turn(&mut d, alpha);
    let task = crate::thread_tool::Delegate { agent: Some("Codex".into()), ..delegate("review parser") };
    let (ok, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(task), 5);
    assert!(ok, "{out}");
    let (task, child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    wait_task(&mut d, task, 30);
    let k = task_of(&mut d, task);
    assert_eq!(k.status, TaskStatus::Failed);
    assert!(k.result.as_deref().is_some_and(|r| r.contains("doesn't offer mode read-only")), "{:?}", k.result);
    assert!(by_row(&mut d, child, |t| !t.blocks.iter().any(|b| matches!(b, Block::Text(_)))), "the agent never answered");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A child's permission, answered in its tab, answers the child, even when
/// the parent waits on a permission with the same id.
#[gpui::test]
fn a_permission_answered_in_the_child_tab_answers_the_child(cx: &mut TestAppContext) {
    use crate::model::{Block, Permission};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", vec![Block::User(crate::model::Message::now("plan it"))]);
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    let child = out["childThreadId"].as_i64().unwrap();
    wait_row(&mut d, child, 30, |t| t.state == crate::model::ThreadState::Waiting);
    let (child_id, (id, answers, tool)) = by_row(&mut d, child, |t| (t.id, t.blocks.iter().find_map(|b| if let Block::Permission(p) = b { Some((p.id, p.answers.clone(), p.tool.clone())) } else { None }).unwrap()));
    d.act(|s, _| {
        let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == alpha).unwrap();
        t.blocks.push(Block::Permission(Permission { id, title: "Run rm -rf build".into(), answers: answers.clone(), chosen: None, tool: tool.clone() }));
    });
    show(&mut d, alpha);
    let card = d.cx.debug_bounds("child-card").unwrap();
    d.cx.simulate_click(card.center(), Modifiers::none());
    d.settle();
    let allow = d.cx.debug_bounds(Box::leak(format!("permission-allow-{child_id}").into_boxed_str())).expect("the child's permission in its tab");
    d.cx.simulate_click(allow.center(), Modifiers::none());
    d.settle();
    let chosen = |d: &mut Driver, f: &dyn Fn(&crate::model::Thread) -> bool| {
        d.read(|s| s.projects.iter().flat_map(|p| &p.threads).find(|t| f(t)).unwrap().blocks.iter().find_map(|b| if let Block::Permission(p) = b { Some(p.chosen.clone()) } else { None }).flatten())
    };
    assert!(chosen(&mut d, &|t| t.stored == Some(child)).is_some(), "the child is answered");
    assert_eq!(chosen(&mut d, &|t| t.id == alpha), None, "the parent's own request is left alone");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A child's question, answered from its tab, answers the child.
#[gpui::test]
fn a_question_answered_in_the_child_tab_answers_the_child(cx: &mut TestAppContext) {
    use crate::model::Block;
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, _) = caller(&mut d, "Alpha", vec![Block::User(crate::model::Message::now("plan it"))]);
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("a question for you")), 5);
    let child = out["childThreadId"].as_i64().unwrap();
    wait_row(&mut d, child, 30, |t| t.state == crate::model::ThreadState::Waiting);
    let (child_id, ask) = by_row(&mut d, child, |t| (t.id, t.blocks.iter().find_map(|b| if let Block::Ask(a) = b { Some(a.id) } else { None }).unwrap()));
    show(&mut d, alpha);
    d.act(|s, cx| {
        s.pick(child_id, ask, "question_0".into(), "Redis".into(), cx);
        s.reply(child_id, ask, false, cx);
    });
    let answered = by_row(&mut d, child, |t| t.blocks.iter().any(|b| matches!(b, Block::Ask(a) if a.outcome.is_some())));
    assert!(answered, "the child's question is answered");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A thread an agent launches comes with a first message: an empty one isn't
/// kept, and the person's next new thread would take it over.
#[gpui::test]
fn launching_needs_a_first_message(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    use crate::thread_tool::{NewThread, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let alpha = add_thread(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
    mid_turn(&mut d, alpha);
    let before = d.read(|s| s.projects[s.project].threads.len());
    let (ok, why) = call_threads(&mut d, alpha, ThreadCall::Launch(NewThread { title: Some("Docs".into()), ..Default::default() }), 5);
    assert!(!ok && why.as_str().unwrap().contains("message"), "{why}");
    assert_eq!(d.read(|s| s.projects[s.project].threads.len()), before, "no blank thread left behind");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// `thread_interrupt` with `stop` pauses the thread's hand-offs too.
#[gpui::test]
fn interrupting_with_stop_pauses_the_threads_children(cx: &mut TestAppContext) {
    use crate::task::TaskStatus;
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    let (task, child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    wait_row(&mut d, child, 30, |t| t.ready && t.state.busy());
    let (beta, _) = caller(&mut d, "Beta", Vec::new());
    let (ok, out) = call_threads(&mut d, beta, ThreadCall::Interrupt { thread: alpha_row, stop: true }, 5);
    assert!(ok, "{out}");
    assert_eq!(task_of(&mut d, task).status, TaskStatus::Paused);
    wait_row(&mut d, child, 30, |t| !t.state.busy());
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The person's Stop pauses the parent's hand-offs; its next message from
/// the person sets them going again.
#[gpui::test]
fn stopping_the_parent_pauses_its_children_until_it_hears_from_the_person(cx: &mut TestAppContext) {
    use crate::model::{Block, Sender};
    use crate::task::{Delivery, TaskStatus};
    use crate::thread_tool::ThreadCall;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", vec![Block::User(crate::model::Message::now("plan it"))]);
    let (_, out) = call_threads(&mut d, alpha, ThreadCall::Delegate(delegate("review parser")), 5);
    let (task, child) = (out["taskId"].as_i64().unwrap(), out["childThreadId"].as_i64().unwrap());
    wait_row(&mut d, child, 30, |t| t.ready && t.state.busy());
    d.act(|s, cx| {
        let at = s.projects[s.project].threads.iter().position(|t| t.id == alpha).unwrap();
        s.select_thread(at, cx);
        s.stop(cx);
    });
    wait_row(&mut d, child, 30, |t| !t.state.busy());
    d.settle();
    let k = task_of(&mut d, task);
    assert_eq!((k.status, k.delivery), (TaskStatus::Paused, Delivery::Owed), "paused, its result still to come");
    assert!(from_chat(&mut d, alpha_row).is_empty(), "the stopped parent isn't woken");
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("now try the lexer too", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    d.settle();
    assert_eq!(task_of(&mut d, task).status, TaskStatus::Running, "set going again");
    let last = by_row(&mut d, child, |t| t.blocks.iter().rev().find_map(|b| if let Block::User(m) = b { Some(m.from.clone()) } else { None }));
    assert!(matches!(last, Some(Sender::Thread { id, .. }) if id == alpha_row), "told to carry on, by its parent: {last:?}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A wake left queued when Chat quit is sent when Chat opens again.
#[gpui::test]
fn a_queued_wake_is_sent_after_a_restart(cx: &mut TestAppContext) {
    use crate::model::{Block, Message, Sender};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let alpha_row;
    {
        let mut d = boot(cx, &config);
        d.settle();
        let (alpha, row) = caller(&mut d, "Alpha", vec![Block::User(Message::now("plan it"))]);
        alpha_row = row;
        d.act(|s, _| {
            let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == alpha).unwrap();
            t.submit_from(Sender::Chat, "Delegated task 9 (docs) in child thread 4 [completed]:\nwrote them", "Delegated task 9 (docs) in child thread 4 [completed]:\nwrote them".into(), false);
            assert_eq!(t.queued.len(), 1, "queued behind the turn");
            t.state = crate::model::ThreadState::Done;
            s.save_now();
        });
    }
    let mut d = boot(cx, &config);
    d.settle();
    let sent = from_chat(&mut d, alpha_row);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(by_row(&mut d, alpha_row, |t| t.queued.len()), 0);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Stop reaches a grandchild even when the child between has ended its turn.
#[gpui::test]
fn stop_pauses_grandchildren_below_a_child_that_ended_its_turn(cx: &mut TestAppContext) {
    use crate::task::TaskStatus;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    let (_, c_row) = ended_task(&mut d, alpha_row, "Middle", TaskStatus::Completed, "handed it on");
    let (g_task, _) = ended_task(&mut d, c_row, "Grandchild", TaskStatus::Running, "");
    d.act(|s, cx| {
        let at = s.projects[s.project].threads.iter().position(|t| t.id == alpha).unwrap();
        s.select_thread(at, cx);
        s.stop(cx);
    });
    assert_eq!(task_of(&mut d, g_task).status, TaskStatus::Paused);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A result already owed waits while its thread is stopped or paused.
#[gpui::test]
fn a_stopped_or_paused_thread_is_not_woken_by_an_owed_result(cx: &mut TestAppContext) {
    use crate::task::{Delivery, TaskStatus};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    let (done, _) = ended_task(&mut d, alpha_row, "Docs", TaskStatus::Completed, "wrote the docs");
    d.act(|s, cx| {
        let t = s.projects[s.project].threads.iter_mut().find(|t| t.id == alpha).unwrap();
        (t.state, t.last_outcome) = (crate::model::ThreadState::Done, Some(crate::model::TurnOutcome::Stopped));
        s.deliver_owed(alpha_row, cx);
    });
    assert!(from_chat(&mut d, alpha_row).is_empty(), "the person just stopped it");
    assert_eq!(task_of(&mut d, done).delivery, Delivery::Owed);
    // A paused child holds its own children's results the same way.
    let (beta, beta_row) = caller(&mut d, "Beta", Vec::new());
    let (_, c_row) = ended_task(&mut d, beta_row, "Middle", TaskStatus::Paused, "");
    ended_task(&mut d, c_row, "Grandchild", TaskStatus::Completed, "found it");
    let _ = beta;
    d.act(|s, cx| s.deliver_owed(c_row, cx));
    assert!(from_chat(&mut d, c_row).is_empty(), "a paused child isn't set going by a result");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Any message to a thread reopens the hand-offs its stop paused, not only the person's.
#[gpui::test]
fn a_message_from_another_thread_resumes_paused_hand_offs(cx: &mut TestAppContext) {
    use crate::task::TaskStatus;
    use crate::thread_tool::{SendMode, ThreadCall};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let (alpha, alpha_row) = caller(&mut d, "Alpha", Vec::new());
    idle(&mut d, alpha);
    let (paused, _) = ended_task(&mut d, alpha_row, "Docs", TaskStatus::Paused, "");
    let (beta, _) = caller(&mut d, "Beta", Vec::new());
    let (ok, out) = call_threads(&mut d, beta, ThreadCall::Send { thread: alpha_row, message: "go on".into(), mode: SendMode::Auto }, 5);
    assert!(ok, "{out}");
    assert_eq!(task_of(&mut d, paused).status, TaskStatus::Running);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A README's images lay out as on GitHub: an `<img width>` at that width,
/// centred when its block asks, and a big screenshot across the page.
#[gpui::test]
fn lays_out_readme_images_like_github(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    std::fs::create_dir_all(project.join("assets")).unwrap();
    image::RgbaImage::from_pixel(256, 256, image::Rgba([200, 40, 40, 255])).save(project.join("assets/icon.png")).unwrap();
    image::RgbaImage::from_pixel(1600, 900, image::Rgba([40, 120, 200, 255])).save(project.join("assets/shot.png")).unwrap();
    let readme = project.join("README.md");
    std::fs::write(
        &readme,
        "<p align=\"center\">\n  <img src=\"assets/icon.png\" width=\"128\" alt=\"icon\">\n</p>\n\n# App\n\n![shot](assets/shot.png)\n",
    )
    .unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| s.open(TabKind::File(readme.clone()), cx));
    d.settle();
    d.act(|s, cx| {
        s.previews.insert(readme.clone(), super::editing::Preview::Rendered);
        cx.notify();
    });
    d.settle();
    let page = d.cx.debug_bounds("file-rendered").expect("drawn");
    let icon = d.cx.debug_bounds("md-image assets/icon.png").expect("the icon draws");
    let shot = d.cx.debug_bounds("md-image assets/shot.png").expect("the screenshot draws");
    assert_eq!(icon.size.width, px(128.), "the width the tag asks for: {icon:?}");
    assert_eq!(icon.size.height, px(128.), "keeping its shape: {icon:?}");
    let off_centre = (icon.center().x - page.center().x).abs();
    assert!(off_centre < px(2.), "centred: {icon:?} in {page:?}");
    assert!(shot.size.width > px(600.) && shot.size.width < page.size.width, "as wide as the page allows: {shot:?} in {page:?}");
    let shape = f32::from(shot.size.height) / f32::from(shot.size.width);
    assert!((shape - 0.5625).abs() < 0.01, "its own shape: {shot:?}");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Markdown and SVG files can show as source, drawn, or both side by side,
/// picked from the file's header; other files have no such choice. Mermaid
/// fences in Markdown draw as their diagrams.
#[gpui::test]
fn draws_markdown_and_svg_beside_their_source(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let notes = project.join("NOTES.md");
    std::fs::write(&notes, "# Notes\n\nSome *words*.\n\n![shot](docs/shot.png)\n\n```mermaid\nflowchart LR\n  A --> B\n```\n").unwrap();
    std::fs::create_dir_all(project.join("docs")).unwrap();
    image::RgbaImage::from_pixel(40, 20, image::Rgba([40, 120, 200, 255])).save(project.join("docs/shot.png")).unwrap();
    let logo = project.join("logo.svg");
    std::fs::write(&logo, r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><rect width="40" height="40" fill="red"/></svg>"#).unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    let main_rs = project.join("src/main.rs");
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    d.settle();
    assert!(d.cx.debug_bounds("preview-split").is_none(), "Rust has nothing to draw");

    for file in [notes, logo] {
        d.act(|s, cx| s.open(TabKind::File(file.clone()), cx));
        d.settle();
        assert_eq!(d.read(|s| s.previews.get(&file).copied()), None, "source first");

        let split = d.cx.debug_bounds("preview-split").expect("the header offers a split");
        d.cx.simulate_click(split.center(), Modifiers::none());
        d.settle();
        let (editor, drawn) = (d.cx.debug_bounds("file-editor").unwrap(), d.cx.debug_bounds("file-rendered").unwrap());
        assert!(editor.right() <= drawn.left(), "source left of the drawing: {editor:?} {drawn:?}");

        let rendered = d.cx.debug_bounds("preview-rendered").unwrap();
        d.cx.simulate_click(rendered.center(), Modifiers::none());
        d.settle();
        let mode = d.read(|s| s.previews.get(&file).copied());
        assert_eq!(mode, Some(super::editing::Preview::Rendered));
        // A gone element's bounds linger, so judge by the drawing taking the whole pane.
        let whole = d.cx.debug_bounds("file-rendered").unwrap();
        assert_eq!(whole.left(), editor.left(), "{file:?} shows only drawn");
        assert!(whole.size.width > editor.size.width + drawn.size.width);
        if file.extension().is_some_and(|e| e == "md") {
            let diagram = d.cx.debug_bounds("mermaid-diagram").expect("the fence draws as a diagram");
            assert!(diagram.size.height > px(30.), "{diagram:?}");
            let drawn = d.cx.debug_bounds("mermaid-picture").expect("the diagram's picture");
            let want = chat_widgets::mermaid::diagram("flowchart LR\n  A --> B", &chat_widgets::theme::Palette::for_tests(true)).unwrap();
            let (shape, want) = (drawn.size.height / drawn.size.width, want.height / want.width);
            assert!((shape - want).abs() < 0.02, "the diagram keeps its shape: {drawn:?}, {want}");
            let shot = d.cx.debug_bounds("md-image docs/shot.png").expect("a relative image draws");
            assert!(shot.size.width > px(10.), "{shot:?}");
        }
    }
}

/// The model picker lists every provider's models under its name, favorites
/// first; a provider turned off leaves it; and picking another provider's
/// model moves a blank thread there, on that model.
#[gpui::test]
fn the_model_picker_groups_every_providers_models_with_favorites_first(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, _| s.settings.agents.clear());
    let claude = stand_in(&mut d, &project, "Claude Code", "claude-agent-acp");
    let codex = stand_in(&mut d, &project, "Codex", "codex-acp");
    d.act(|s, _| {
        s.settings.agent = claude;
        // Codex hasn't connected this run; what it offered last time is listed.
        let known = crate::settings::KnownModels { setting: "model".into(), models: vec![("gpt-5".into(), "GPT-5".into()), ("gpt-5-mini".into(), "GPT-5 mini".into())] };
        s.settings.known_models.insert("Codex".into(), known);
    });
    d.cx.dispatch_action(super::NewThread);
    d.settle();
    d.wait("Claude's session", 10, |d| d.read(|s| s.current_thread().is_some_and(|t| t.ready && t.settings.iter().any(|x| x.role == crate::agent::Role::Model))));
    assert_eq!(d.read(|s| s.current_thread().unwrap().agent), claude);
    assert!(d.cx.debug_bounds("agent-button").is_none(), "no provider picker");

    let ws = d.ws.clone();
    let outline = |d: &mut Driver| {
        let ws = ws.clone();
        d.cx.update(|_, cx| ws.read(cx).popup.clone().map(|m| m.read(cx).outline(cx))).unwrap_or_default()
    };
    let open = |d: &mut Driver| {
        let at = d.cx.debug_bounds("model-button").expect("the model button").center();
        d.cx.simulate_click(at, Modifiers::none());
        d.settle();
    };
    open(&mut d);
    assert_eq!(outline(&mut d), ["# Claude Code", "Mock Large", "Mock Small", "# Codex", "GPT-5", "GPT-5 mini"]);

    // A favorite is listed first as well, with its star on, wherever it's from.
    d.act(|s, _| {
        let spec = s.settings.agents[codex].clone();
        assert!(s.settings.toggle_agent_model_favorite(&spec, "gpt-5-mini"));
    });
    d.settle();
    assert_eq!(outline(&mut d), ["# Favorites", "GPT-5 mini *", "# Claude Code", "Mock Large", "Mock Small", "# Codex", "GPT-5", "GPT-5 mini *"]);

    // Turned off, Codex leaves the picker, favorites and all; the thread's own provider can't go.
    d.act(|s, _| assert!(s.settings.set_provider_enabled(crate::settings::ProviderId::Codex, false)));
    d.settle();
    assert_eq!(outline(&mut d), ["# Claude Code", "Mock Large", "Mock Small"]);
    d.act(|s, _| assert!(!s.settings.set_provider_enabled(crate::settings::ProviderId::ClaudeCode, false), "the last provider on stays on"));
    d.act(|s, _| assert!(s.settings.set_provider_enabled(crate::settings::ProviderId::Codex, true)));
    d.settle();

    // Picking Codex's model hands the blank thread to Codex, starting on that model; the next
    // thread in the project starts there too.
    let picked = d.cx.update(|window, cx| {
        let menu = ws.read(cx).popup.clone().expect("the model picker");
        menu.update(cx, |m, cx| m.pick("GPT-5", window, cx))
    });
    assert!(picked);
    d.settle();
    let (agent, picks) = d.read(|s| s.current_thread().map(|t| (t.agent, t.picks.clone())).unwrap());
    assert_eq!(agent, codex);
    assert!(picks.contains(&("model".into(), "gpt-5".into())), "{picks:?}");
    assert_eq!(d.read(|s| s.starting_agent(s.project)), codex);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Dragging the effort thumb sends only the stop it is let go on, and the
/// popover stays where it opened while the button's label changes under it.
#[gpui::test]
fn dragging_the_effort_thumb_sends_only_where_it_lands(cx: &mut TestAppContext) {
    use crate::agent::Role;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, _| s.settings.agents.clear());
    let claude = stand_in(&mut d, &project, "Claude Code", "claude-agent-acp");
    d.act(|s, _| s.settings.agent = claude);
    d.cx.dispatch_action(super::NewThread);
    d.settle();
    d.wait("the session", 10, |d| d.read(|s| s.current_thread().is_some_and(|t| t.ready && t.settings.iter().any(|x| x.role == Role::Effort))));
    let effort = |d: &mut Driver| d.read(|s| s.setting(Role::Effort).map(|e| e.current.clone()).unwrap());
    assert_eq!(effort(&mut d), "high");
    d.act(|s, cx| s.toggle_effort(cx));
    d.settle();
    let popover = d.cx.debug_bounds("effort-popover").expect("the slider");
    let track = d.cx.debug_bounds("effort-track").expect("its track");
    let (start, end) = (point(track.left() + px(4.), track.center().y), point(track.right() - px(4.), track.center().y));
    d.cx.simulate_mouse_down(end, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_move(start, Some(MouseButton::Left), Modifiers::none());
    d.settle();
    // Held at the first stop: shown there, nothing sent yet.
    assert_eq!(d.read(|s| s.effort_drag.clone()), Some("low".to_string()));
    assert_eq!(effort(&mut d), "high");
    d.cx.simulate_mouse_move(track.center(), Some(MouseButton::Left), Modifiers::none());
    d.cx.simulate_mouse_up(track.center(), MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.effort_drag.clone()), None);
    d.wait("the agent to take medium", 10, |d| d.read(|s| s.setting(Role::Effort).is_some_and(|e| e.current == "medium")));
    d.settle();
    let after = d.cx.debug_bounds("effort-popover").expect("still open");
    assert_eq!(after.origin, popover.origin, "the slider stays put while the button's label changes");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// An agent at work breathes on the rail: a few dozen frames a second while the
/// window is in front, and none behind other windows, where nobody sees it and
/// every frame would cost battery.
#[gpui::test]
fn pulses_only_while_the_window_is_in_front(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| s.start_thread(cx));
    d.act(|s, _| s.projects[s.project].threads[0].state = super::ThreadState::Running);
    let frames = Rc::new(std::cell::Cell::new(0));
    let ws = d.ws.clone();
    let counted = frames.clone();
    let _watch = d.cx.update(|_, cx| cx.observe(&ws, move |_, _| counted.set(counted.get() + 1)));
    // A second of the app left alone, as frames asked for by anything.
    let second = |d: &mut Driver, active: bool| {
        d.act(|s, cx| {
            s.window_active = active;
            cx.notify();
        });
        frames.set(0);
        for _ in 0..100 {
            d.cx.executor().advance_clock(Duration::from_millis(10));
            d.cx.run_until_parked();
        }
        frames.get()
    };
    let front = second(&mut d, true);
    assert!((20..=40).contains(&front), "{front} frames in a second with the window in front");
    assert_eq!(second(&mut d, false), 0, "frames behind other windows");
    // Back in front, it breathes again; once the agent is done, it stops.
    assert!(second(&mut d, true) >= 20);
    d.act(|s, _| s.projects[s.project].threads[0].state = super::ThreadState::Idle);
    assert!(second(&mut d, true) <= 1, "frames once the agent is done");
}

/// The commit button breathes while a message is being written. It's drawn in
/// the side panel, built before the rest of the window, so its beat must count
/// as much as the rail's.
#[gpui::test]
fn commit_button_breathes_while_writing(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    std::fs::write(project.join("change.txt"), "x").unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.side_open = true;
        s.side = super::Side::Changes;
        s.refresh_git(cx);
    });
    d.wait("the repository's state", 10, |d| d.read(|s| s.git_snapshot().is_some()));
    let writing = project.clone();
    d.act(move |s, cx| {
        s.window_active = true;
        s.commit_writing = Some((writing, gpui::Task::ready(())));
        cx.notify();
    });
    let frames = Rc::new(std::cell::Cell::new(0));
    let ws = d.ws.clone();
    let counted = frames.clone();
    let _watch = d.cx.update(|_, cx| cx.observe(&ws, move |_, _| counted.set(counted.get() + 1)));
    for _ in 0..100 {
        d.cx.executor().advance_clock(Duration::from_millis(10));
        d.cx.run_until_parked();
    }
    assert!((20..=40).contains(&frames.get()), "{} frames in a second while writing", frames.get());
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
