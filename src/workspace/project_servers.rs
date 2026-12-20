//! Discover launch commands and supervise the servers started from a project.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{Disableable, IconName, Sizable, button::Button, scroll::ScrollableElement, tooltip::Tooltip};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Command as Process, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

const LOG_LIMIT: usize = 32 * 1024;
/// How long a swipe may pause and still be the same swipe.
const SWIPE_PAUSE: Duration = Duration::from_millis(120);

/// Which list a swipe over an open log moves: the log, or the panel it's in.
/// gpui would move both at once. It's settled as the swipe starts and kept
/// until it ends, so a log that reaches its end doesn't hand the rest of the
/// swipe to the panel.
#[derive(Clone, Copy, Default)]
struct Swipe {
    log: bool,
    moved: Option<Instant>,
}

impl Swipe {
    /// Whether this turn of the wheel is the log's. A new swipe goes to the
    /// log only if the log `can_move` the way it's going.
    fn take(&mut self, started: bool, now: Instant, can_move: bool) -> bool {
        if started || self.moved.is_none_or(|at| now.duration_since(at) > SWIPE_PAUSE) {
            self.log = can_move;
        }
        self.moved = Some(now);
        self.log
    }
}

/// Whether a list at `offset` (zero at its top, `-max` at its end) has anywhere to go by `delta`.
fn can_move(offset: Pixels, max: Pixels, delta: Pixels) -> bool {
    if delta > px(0.) { offset < px(-0.5) } else { offset > px(0.5) - max }
}

/// A server's terminal output as lines to read: escapes (colours, cursor
/// moves) dropped, a carriage return starting its line over, as a progress
/// line does, and a backspace taking back a character, as typing echoes it.
fn readable(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let (mut out, mut line) = (String::with_capacity(text.len()), String::new());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: parameters up to a final byte.
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // OSC and kin: up to BEL or ESC \.
                Some(']' | 'P' | '_' | '^') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                Some('(' | ')' | '#') => {
                    chars.next();
                }
                _ => {}
            },
            '\n' => {
                out.push_str(&line);
                out.push('\n');
                line.clear();
            }
            '\r' if chars.peek().is_some_and(|c| *c == '\n' || *c == '\r') => {}
            '\r' => line.clear(),
            '\x08' => {
                line.pop();
            }
            '\t' => line.push(c),
            c if c.is_control() => {}
            c => line.push(c),
        }
    }
    out.push_str(&line);
    out
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    dir: PathBuf,
    name: String,
    custom: bool,
}

#[derive(Clone)]
struct Launch {
    program: String,
    args: Vec<String>,
    description: String,
}

type Commands = BTreeMap<Key, Launch>;

#[derive(Default)]
pub(super) struct ProjectServers {
    commands: Commands,
    errors: Vec<String>,
    runs: BTreeMap<Key, Run>,
    listeners: Vec<(dev_servers::DevServer, Option<u32>)>,
    logs: Option<Key>,
    scanning: Option<Vec<PathBuf>>,
    scanned: bool,
}

impl ProjectServers {
    /// What the panel shows of its runs: each one's status, and how much
    /// output the logs on show have taken in, the panel's and the one in a
    /// window (`windowed`). The app is drawn again only when this changes: a
    /// redraw holds up the page in the browser beside it.
    fn pulse(&self, windowed: Option<&Key>) -> (Vec<Status>, u64) {
        let statuses = self.runs.values().map(Run::status).collect();
        let written = |key: &Key| self.runs.get(key).map_or(0, |run| run.written.load(Ordering::Relaxed));
        let panel = self.logs.as_ref();
        let logged = panel.map_or(0, written) + windowed.filter(|key| Some(*key) != panel).map_or(0, written);
        (statuses, logged)
    }
}

/// A server's log in a window of its own over the app, as Settings is: all
/// the output that's kept, with room to read it.
pub(super) struct LogWindow {
    /// The server whose log it shows, kept while the window fades out.
    of: Option<(ProjectId, Key)>,
    open: bool,
    motion: Motion,
    focus: FocusHandle,
    scroll: ScrollHandle,
    return_focus: Option<FocusHandle>,
}

impl LogWindow {
    pub(super) fn new(cx: &mut App) -> Self {
        Self { of: None, open: false, motion: Motion::opening(0).closing(0), focus: cx.focus_handle(), scroll: ScrollHandle::new(), return_focus: None }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// Whether it's over the app, open or still fading out: a page in the
    /// browser, drawn over everything, is hidden for as long.
    pub(super) fn covers(&self) -> bool {
        self.open || !self.motion.finished()
    }
}

fn manager(dir: &Path, project: &Path, declared: Option<&str>) -> String {
    let supported = ["pnpm", "yarn", "bun", "npm"];
    if let Some(name) = declared
        .and_then(|s| s.split('@').next())
        .filter(|n| supported.contains(n))
    {
        return name.into();
    }
    for folder in dir
        .ancestors()
        .take_while(|folder| folder.starts_with(project))
    {
        for (name, files) in [
            ("pnpm", &["pnpm-lock.yaml"][..]),
            ("yarn", &["yarn.lock"][..]),
            ("bun", &["bun.lock", "bun.lockb"][..]),
            ("npm", &["package-lock.json", "npm-shrinkwrap.json"][..]),
        ] {
            if files.iter().any(|file| folder.join(file).is_file()) {
                return name.into();
            }
        }
    }
    "npm".into()
}

fn discover(roots: &[PathBuf]) -> (Commands, Vec<String>) {
    let mut commands = Commands::new();
    let mut errors = Vec::new();
    for root in roots {
        let Ok(root) = root.canonicalize() else {
            continue;
        };
        let config = root.join(".chat/servers.json");
        match std::fs::read(&config) {
            Ok(bytes) => match serde_json::from_slice::<BTreeMap<String, String>>(&bytes) {
                Ok(entries) => {
                    for (name, command) in entries {
                        if name.trim().is_empty() || command.trim().is_empty() {
                            errors.push(format!(
                                "{} contains an empty server name or command.",
                                config.display()
                            ));
                            continue;
                        }
                        commands.insert(
                            Key {
                                dir: root.clone(),
                                name,
                                custom: true,
                            },
                            Launch {
                                program: "/bin/sh".into(),
                                args: vec!["-c".into(), command.clone()],
                                description: command,
                            },
                        );
                    }
                }
                Err(error) => errors.push(format!("{}: {error}", config.display())),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => errors.push(format!("{}: {error}", config.display())),
        }

        for entry in ignore::WalkBuilder::new(&root)
            .filter_entry(|entry| {
                entry.depth() == 0
                    || !entry.file_type().is_some_and(|kind| kind.is_dir())
                    || !matches!(
                        entry.file_name().to_str(),
                        Some("node_modules" | "vendor" | "target" | "dist" | "build")
                    )
            })
            .build()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry.file_name() == "package.json"
                    && entry.file_type().is_some_and(|kind| kind.is_file())
            })
        {
            let Some(dir) = entry.path().parent() else {
                continue;
            };
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            let Ok(package) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                continue;
            };
            let Some(scripts) = package
                .get("scripts")
                .and_then(|scripts| scripts.as_object())
            else {
                continue;
            };
            let program = manager(
                dir,
                &root,
                package
                    .get("packageManager")
                    .and_then(|manager| manager.as_str()),
            );
            for (name, script) in scripts {
                if !matches!(name.split(':').next(), Some("dev" | "start" | "serve" | "preview" | "server")) {
                    continue;
                }
                let Some(script) = script.as_str().filter(|script| !script.trim().is_empty()) else {
                    continue;
                };
                commands.insert(
                    Key { dir: dir.into(), name: name.clone(), custom: false },
                    Launch { description: script.into(), program: program.clone(), args: vec!["run".into(), name.clone()] },
                );
            }
        }
    }
    (commands, errors)
}

#[derive(Clone, Debug, PartialEq)]
enum Status {
    Starting,
    Running(u32),
    Stopping,
    Stopped,
    Failed(String),
}

impl Status {
    fn active(&self) -> bool {
        matches!(self, Self::Starting | Self::Running(_) | Self::Stopping)
    }
}

struct Run {
    launch: Launch,
    status: Arc<Mutex<Status>>,
    output: Arc<Mutex<VecDeque<u8>>>,
    /// Bytes of output taken in so far: the log is capped, so its length can't say it grew.
    written: Arc<AtomicU64>,
    stop: Option<mpsc::Sender<()>>,
    /// Bytes for the process to read, as if typed at its terminal.
    input: mpsc::Sender<Vec<u8>>,
}

impl Run {
    /// Type `bytes` at the process's terminal. Whether it was running to take them.
    fn send(&self, bytes: Vec<u8>) -> bool {
        matches!(self.status(), Status::Running(_)) && self.input.send(bytes).is_ok()
    }

    fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn stop(&mut self) {
        let Some(sender) = self.stop.take() else {
            return;
        };
        let mut status = self.status.lock().unwrap();
        if status.active() && sender.send(()).is_ok() {
            *status = Status::Stopping;
        }
    }
}

fn start(key: &Key, launch: Launch) -> Run {
    let (send, recv) = mpsc::channel();
    let (input, typed) = mpsc::channel();
    let status = Arc::new(Mutex::new(Status::Starting));
    let output = Arc::new(Mutex::new(VecDeque::new()));
    let written = Arc::new(AtomicU64::new(0));
    let run = Run {
        launch: launch.clone(),
        status: status.clone(),
        output: output.clone(),
        written: written.clone(),
        stop: Some(send),
        input,
    };
    let dir = key.dir.clone();
    let result = std::thread::Builder::new()
        .name("project-server".into())
        .spawn(move || {
            let result = supervise(&dir, launch, &status, output, written, recv, typed);
            *status.lock().unwrap() = match result {
                Ok(()) => Status::Stopped,
                Err(error) => Status::Failed(error),
            };
        });
    if let Err(error) = result {
        *run.status.lock().unwrap() = Status::Failed(error.to_string());
    }
    run
}

/// A terminal for a server to run on: its far end, which the server takes as
/// its own, and the near end we read its output from and type into. Tools
/// such as Vite take keys only from a terminal.
fn open_pty() -> io::Result<(File, OwnedFd)> {
    let (mut near, mut far) = (-1, -1);
    let mut size = libc::winsize { ws_row: 40, ws_col: 120, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: openpty fills in two descriptors we then own; no name or termios is asked for.
    if unsafe { libc::openpty(&mut near, &mut far, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just opened and are ours alone.
    let (near, far) = unsafe { (File::from_raw_fd(near), OwnedFd::from_raw_fd(far)) };
    for fd in [std::os::fd::AsRawFd::as_raw_fd(&near), std::os::fd::AsRawFd::as_raw_fd(&far)] {
        // Other processes started meanwhile mustn't hold the terminal open.
        // SAFETY: fd is open, and setting FD_CLOEXEC touches nothing else.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((near, far))
}

fn supervise(
    dir: &Path,
    launch: Launch,
    status: &Arc<Mutex<Status>>,
    output: Arc<Mutex<VecDeque<u8>>>,
    written: Arc<AtomicU64>,
    stop: mpsc::Receiver<()>,
    typed: mpsc::Receiver<Vec<u8>>,
) -> Result<(), String> {
    let (near, far) = open_pty().map_err(|error| error.to_string())?;
    let mut reader = near.try_clone().map_err(|error| error.to_string())?;
    std::thread::Builder::new()
        .name("project-server-output".into())
        .spawn(move || {
            let mut buffer = [0; 4096];
            // The terminal reads as ended (or fails) once the server and all it started have let go of it.
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                let mut log = output.lock().unwrap();
                let excess = (log.len() + count).saturating_sub(LOG_LIMIT);
                log.drain(..excess);
                log.extend(&buffer[..count]);
                written.fetch_add(count as u64, Ordering::Relaxed);
            }
        })
        .map_err(|error| error.to_string())?;
    let typing = status.clone();
    std::thread::Builder::new()
        .name("project-server-input".into())
        .spawn(move || {
            let mut near = near;
            loop {
                match typed.recv_timeout(Duration::from_millis(250)) {
                    Ok(bytes) => {
                        if near.write_all(&bytes).is_err() {
                            break;
                        }
                    }
                    // Let go of the terminal once the run is over.
                    Err(mpsc::RecvTimeoutError::Timeout) if typing.lock().unwrap().active() => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|error| error.to_string())?;
    let stdout = far.try_clone().map_err(|error| error.to_string())?;
    let stderr = far.try_clone().map_err(|error| error.to_string())?;
    let mut command = Process::new(&launch.program);
    command
        .args(launch.args)
        .current_dir(dir)
        .stdin(Stdio::from(far))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .env("TERM", "dumb")
        .env("NO_COLOR", "1");
    // SAFETY: only async-signal-safe calls between fork and exec. The server
    // leads a session of its own, so its whole group can be signalled, with
    // the terminal as its own: ⌃C typed there interrupts it.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    if let Some(path) = crate::agent::shell_path() {
        command.env("PATH", path);
    }
    let mut state = status.lock().unwrap();
    if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(());
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("Couldn’t start {}: {error}", launch.program))?;
    drop(command);
    *state = Status::Running(child.id());
    drop(state);
    loop {
        if !matches!(
            stop.recv_timeout(Duration::from_millis(150)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            let group = format!("-{}", child.id());
            signal_group("-TERM", &group);
            std::thread::sleep(Duration::from_millis(500));
            // Keep the leader unreaped until after the group has been signalled.
            signal_group("-KILL", &group);
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        match child.try_wait() {
            Ok(None) => {}
            Ok(Some(exit)) if exit.success() => return Ok(()),
            Ok(Some(exit)) => return Err(format!("Exited with {exit}")),
            Err(error) => return Err(error.to_string()),
        }
    }
}

fn signal_group(signal: &str, group: &str) {
    let _ = Process::new("/bin/kill")
        .args([signal, "--", group])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn listeners(roots: &[PathBuf]) -> Vec<(dev_servers::DevServer, Option<u32>)> {
    let servers = dev_servers::dev_servers(roots);
    if servers.is_empty() {
        return Vec::new();
    }
    let pids = servers
        .iter()
        .map(|server| server.pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let groups: HashMap<u32, u32> = Process::new("ps")
        .args(["-o", "pid=,pgid=", "-p", &pids])
        .output()
        .ok()
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split_whitespace();
                    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
                })
                .collect()
        })
        .unwrap_or_default();
    servers
        .into_iter()
        .map(|server| {
            let group = groups.get(&server.pid).copied();
            (server, group)
        })
        .collect()
}

impl Workspace {
    pub(super) fn watch_project_servers(&mut self, cx: &mut Context<Self>) {
        if !self.showing_project_servers() || self.watching_project_servers {
            return;
        }
        self.watching_project_servers = true;
        cx.spawn(async move |this, cx| {
            let mut last_scan = None;
            let mut last_project = None;
            let mut last_pulse = None;
            loop {
                let Ok(current) = this.update(cx, |s, cx| {
                    if !s.showing_project_servers() {
                        s.watching_project_servers = false;
                        return None;
                    }
                    let project = s.current_project();
                    let current = (project.id, project.roots());
                    if last_project.as_ref() != Some(&current) {
                        s.refresh_project_servers(cx);
                    }
                    let windowed = s.run_log.of.as_ref().filter(|(project, _)| s.run_log.open && *project == current.0).map(|(_, key)| key);
                    let pulse = s.project_servers.get(&current.0).map(|state| state.pulse(windowed));
                    if pulse != last_pulse {
                        last_pulse = pulse;
                        cx.notify();
                    }
                    Some(current)
                }) else {
                    break;
                };
                let Some((id, roots)) = current else { break };
                if last_project.as_ref() != Some(&(id, roots.clone()))
                    || last_scan.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(2))
                {
                    last_project = Some((id, roots.clone()));
                    last_scan = Some(Instant::now());
                    let found = cx
                        .background_executor()
                        .spawn(async move { listeners(&roots) })
                        .await;
                    let _ = this.update(cx, |s, cx| {
                        if let Some(state) = s.project_servers.get_mut(&id)
                            && state.listeners != found
                        {
                            state.listeners = found;
                            cx.notify();
                        }
                    });
                }
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
            }
        })
        .detach();
    }

    fn showing_project_servers(&self) -> bool {
        (self.run_log.open || (self.side_open && self.side == Side::Servers)) && self.current_project().path.is_some()
    }

    /// Start the command, or stop it if it's running.
    fn toggle_project_server(&mut self, key: &Key, cx: &mut Context<Self>) {
        let id = self.current_project().id;
        let Some(state) = self.project_servers.get_mut(&id) else { return };
        match state.runs.get_mut(key).filter(|run| run.status().active()) {
            Some(run) => run.stop(),
            None => {
                let Some(launch) = state.commands.get(key) else { return };
                state.runs.insert(key.clone(), start(key, launch.clone()));
                self.side_scroll.set_offset(Point::default());
            }
        }
        cx.notify();
    }

    /// Show the server's log in a window over the app.
    fn open_run_log(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_rail_preview(cx);
        self.fade_popover(cx);
        let project = self.current_project().id;
        let log = &mut self.run_log;
        if !log.open {
            log.return_focus = window.focused(cx);
        }
        log.of = Some((project, key));
        log.open = true;
        log.motion = log.motion.toward(true, 170);
        log.scroll.scroll_to_bottom();
        log.focus.focus(window);
        cx.notify();
    }

    pub(super) fn close_run_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.run_log.open {
            return;
        }
        self.run_log.open = false;
        self.run_log.motion = self.run_log.motion.closing(120);
        self.run_log.return_focus.take().unwrap_or_else(|| self.focus.clone()).focus(window);
        cx.notify();
    }

    /// Send a key typed over the log's window to the server it shows, as its
    /// terminal would. Whether the server took it.
    fn type_into_run(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let bytes = if key.modifiers.platform {
            // ⌘V pastes; other ⌘ keys stay the app's.
            match (key.key.as_str(), cx.read_from_clipboard().and_then(|c| c.text())) {
                ("v", Some(text)) => chat_widgets::terminal::paste(&text, false).into_bytes(),
                _ => return false,
            }
        } else if let Some(bytes) = chat_widgets::terminal::key_bytes(key, false) {
            bytes
        } else if let Some(text) = key.key_char.as_ref().filter(|_| !key.modifiers.control && !key.modifiers.function) {
            text.clone().into_bytes()
        } else {
            return false;
        };
        let Some((project, which)) = self.run_log.of.as_ref().filter(|_| self.run_log.open) else { return false };
        let Some(run) = self.project_servers.get(project).and_then(|state| state.runs.get(which)) else { return false };
        if !run.send(bytes) {
            return false;
        }
        // Show what it answers.
        self.run_log.scroll.scroll_to_bottom();
        cx.notify();
        true
    }

    /// What the log's window shows of its server's output.
    #[cfg(test)]
    pub(super) fn run_log_text(&self) -> Option<String> {
        let (project, key) = self.run_log.of.as_ref()?;
        let run = self.project_servers.get(project)?.runs.get(key)?;
        Some(readable(&run.output.lock().unwrap().iter().copied().collect::<Vec<_>>()))
    }

    pub(super) fn run_log_overlay(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let log = &self.run_log;
        if !log.covers() {
            return None;
        }
        let (project, key) = log.of.as_ref()?;
        let state = self.project_servers.get(project)?;
        let run = state.runs.get(key)?;
        let visible = log.motion.frame(window);
        let colors = palette(cx);
        let status = run.status();
        let active = status.active();

        // Follow the process until the reader scrolls up to earlier lines.
        if log.scroll.max_offset().height + log.scroll.offset().y <= px(2.) {
            log.scroll.scroll_to_bottom();
        }
        let bytes = run.output.lock().unwrap().iter().copied().collect::<Vec<_>>();
        let output = readable(&bytes);
        let trimmed = run.written.load(Ordering::Relaxed) > LOG_LIMIT as u64;
        let text = if output.is_empty() { "No output yet.".to_owned() } else { output.clone() };

        let state_label = match &status {
            Status::Starting => row().gap(px(6.)).child(spinner(colors)).child(label(colors, "Starting…")),
            Status::Stopping => row().gap(px(6.)).child(spinner(colors)).child(label(colors, "Stopping…")),
            Status::Running(_) => row()
                .gap(px(5.))
                .child(div().size(px(6.)).rounded_full().bg(rgb(colors.green)))
                .child(label(colors, "Running").text_color(rgb(colors.green))),
            Status::Failed(why) => row()
                .gap_1()
                .text_color(rgb(colors.red))
                .child(icon(IconName::TriangleAlert).size(px(12.)))
                .child(label(colors, format!("Failed · {why}")).text_color(rgb(colors.red))),
            Status::Stopped => row().child(label(colors, "Stopped")),
        };
        let mut ports = row().gap_2().flex_shrink_0();
        if let Status::Running(pid) = status {
            for (listener, _) in state.listeners.iter().filter(|(_, group)| *group == Some(pid)) {
                ports = ports.child(port_link(listener.port, colors, cx).on_mouse_down(MouseButton::Left, cx.listener(|s, _, window, cx| s.close_run_log(window, cx))));
            }
        }
        let target = key.clone();
        let header = row()
            .h(px(52.))
            .flex_shrink_0()
            .pl_4()
            .pr_3()
            .gap_3()
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        row()
                            .gap_2()
                            .child(one_line(key.name.clone(), 18.).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)))
                            .child(state_label.flex_shrink_0()),
                    )
                    .child(
                        one_line(format!("{} · {}", folder_name(&self.projects[self.project], &key.dir), run.launch.invocation()), 16.)
                            .mono_font()
                            .text_size(px(crate::theme::scaled_mono(11.5)))
                            .text_color(rgb(colors.muted)),
                    ),
            )
            .child(ports)
            .child(
                Button::new("server-log-toggle")
                    .label(if active { "Stop" } else { "Start" })
                    .icon(if active { Glyph::Stop } else { Glyph::Play })
                    .outline()
                    .small()
                    .disabled(status == Status::Stopping || (!active && !state.commands.contains_key(key)))
                    .on_click(cx.listener(move |s, _, _, cx| s.toggle_project_server(&target, cx))),
            )
            .child(icon_button("copy-server-log", IconName::Copy, "Copy output").on_click(cx.listener(move |s, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(output.clone()));
                s.show_toast("Output copied", None, None, cx);
            })))
            .child(
                icon_button("close-server-log", IconName::Close, "Close · Esc")
                    .debug_selector(|| "close-server-log".into())
                    .on_click(cx.listener(|s, _, window, cx| s.close_run_log(window, cx))),
            );
        let body = div().relative().flex_1().min_h_0().child(
            div()
                .id("server-log-scroll")
                .size_full()
                .px_4()
                .py_3()
                .overflow_y_scroll()
                .map(own_axis)
                .track_scroll(&log.scroll)
                .mono_font()
                .text_size(px(crate::theme::scaled_mono(12.)))
                .line_height(relative(1.5))
                .text_color(rgb(colors.code))
                .when(trimmed, |s| s.child(label(colors, "Earlier output isn’t kept.").pb_2()))
                .child(text),
        ).vertical_scrollbar(&log.scroll);
        let scrim = div()
            .id("server-log-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.38 * visible))
            .track_focus(&log.focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    s.close_run_log(window, cx);
                } else if s.type_into_run(&e.keystroke, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|s, _, window, cx| s.close_run_log(window, cx)))
            .child(
                col()
                    .id("server-log-window")
                    .debug_selector(|| "server-log-window".into())
                    .relative()
                    .top(px(20. * (1. - visible)))
                    .opacity(visible)
                    .w(px(920.))
                    .max_w(relative(0.94))
                    .h(px(640.))
                    .max_h(relative(0.92))
                    .bg(rgb(colors.background))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .rounded(px(12.))
                    .overflow_hidden()
                    .shadow_xl()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(header)
                    .child(body)
                    .when(matches!(status, Status::Running(_)), |w| {
                        w.child(
                            row()
                                .debug_selector(|| "server-log-typing".into())
                                .h(px(30.))
                                .flex_shrink_0()
                                .px_4()
                                .gap_2()
                                .border_t_1()
                                .border_color(rgb(colors.border))
                                .child(icon(IconName::SquareTerminal).size(px(12.)).text_color(rgb(colors.muted)))
                                .child(label(colors, "Keys you type go to the process · ⌃C interrupts it · Esc closes")),
                        )
                    }),
            )
            .when(!log.open, |s| s.child(div().absolute().inset_0().occlude()));
        Some(deferred(scrim).with_priority(1).into_any_element())
    }

    pub(super) fn refresh_project_servers(&mut self, cx: &mut Context<Self>) {
        let id = self.current_project().id;
        let roots = self.current_project().roots();
        let state = self.project_servers.entry(id).or_default();
        if state.scanning.as_ref() == Some(&roots) {
            return;
        }
        state.scanning = Some(roots.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let scan = roots.clone();
            let (commands, errors) = cx
                .background_executor()
                .spawn(async move { discover(&scan) })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(state) = s.project_servers.get_mut(&id) else {
                    return;
                };
                if state.scanning.as_ref() != Some(&roots) {
                    return;
                }
                state.commands = commands;
                state.errors = errors;
                state.scanning = None;
                state.scanned = true;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn project_servers_view(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let project = self.current_project();
        if project.path.is_none() {
            return placeholder(colors, "Choose a project", "Select a project on the left to see its server commands.").child(
                Button::new("servers-add-project")
                    .label("Add project")
                    .outline()
                    .small()
                    .on_click(cx.listener(|s, _, window, cx| s.add_project(&AddProject, window, cx))),
            );
        }
        let Some(state) = self.project_servers.get(&project.id).filter(|state| state.scanned) else {
            return row().p_3().gap_2().child(spinner(colors)).child(label(colors, "Finding servers…"));
        };

        // A running command keeps its original launch details even if a refresh
        // finds a different script (or its package has been removed).
        let mut active = Vec::new();
        let mut groups = HashSet::new();
        let mut available = BTreeMap::<&Path, Vec<_>>::new();
        let keys = state.commands.keys().chain(state.runs.keys()).collect::<std::collections::BTreeSet<_>>();
        for (index, key) in keys.into_iter().enumerate() {
            let run = state.runs.get(key);
            let status = run.map_or(Status::Stopped, Run::status);
            if let Some(run) = run.filter(|_| status.active()) {
                if let Status::Running(pid) = status {
                    groups.insert(pid);
                }
                active.push((index, key, run, status));
            } else if let Some(launch) = state.commands.get(key) {
                available.entry(&key.dir).or_default().push((index, key, launch, status));
            }
        }
        let no_launches = active.is_empty() && available.is_empty();

        let mut page = col().pb_2().text_size(px(crate::theme::scaled_ui(13.)));
        if !active.is_empty() {
            page = page.child(section(colors, "Active", Some(active.len())));
            for (index, key, run, status) in active {
                let mut item = state.command_row(index, key, &run.launch, &status, cx);
                let folder = folder_name(project, &key.dir);
                let mut details = row().flex_wrap().gap_2().px_2().pb_2();
                if let Status::Running(pid) = status {
                    for (listener, _) in state.listeners.iter().filter(|(_, group)| *group == Some(pid)) {
                        details = details.child(port_link(listener.port, colors, cx));
                    }
                }
                details = details.child(label(colors, folder).truncate());
                item = item.child(details);
                page = page.child(state.with_logs(item, key, &self.side_scroll, window, cx));
            }
        }

        let external = state.listeners.iter().filter(|(_, group)| !group.is_some_and(|pid| groups.contains(&pid))).collect::<Vec<_>>();
        if !external.is_empty() {
            page = page.child(section(colors, "Other local ports", Some(external.len())));
            let roots = project.roots();
            for (server, _) in external {
                page = page.child(
                    row()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .child(
                            col().flex_1().min_w_0().child(one_line(server.command.clone(), 18.).font_weight(FontWeight::MEDIUM)).child(
                                one_line(dev_servers::place(server, &roots), 16.)
                                    .text_color(rgb(colors.muted))
                                    .text_size(px(crate::theme::scaled_ui(12.))),
                            ),
                        )
                        .child(port_link(server.port, colors, cx)),
                );
            }
        }

        if !state.errors.is_empty() {
            for error in &state.errors {
                page = page.child(label(colors, error.clone()).px_3().py_2().text_color(rgb(colors.red)));
            }
        } else if no_launches {
            page = page.child(no_commands(colors, cx));
        }

        for (dir, commands) in available {
            let title = folder_name(project, dir);
            let selector = format!("server-folder-{title}");
            let dir_name = title.clone();
            let id = SharedString::from(format!("server-folder:{}", dir.display()));
            let collapsed = window.use_keyed_state(id.clone(), cx, |_, _| false);
            let closed = *collapsed.read(cx);
            let header = row()
                .id(id)
                .debug_selector(move || selector.clone())
                .cursor_pointer()
                .px_2()
                .gap(px(6.))
                .h(px(30.))
                .text_color(rgb(colors.muted))
                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                .child(icon(if closed { IconName::ChevronRight } else { IconName::ChevronDown }).size(px(12.)))
                .child(icon(if closed { IconName::Folder } else { IconName::FolderOpen }).size(px(14.)))
                .child(one_line(title, 18.).flex_1().min_w_0()
                    .text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::MEDIUM))
                .child(count_badge(colors, commands.len()))
                .on_click(move |_, _, cx| collapsed.update(cx, |closed, cx| {
                    *closed = !*closed;
                    cx.notify();
                }));
            let mut folder = col()
                .debug_selector(move || format!("server-group-{}", dir_name))
                .border_t_1()
                .border_color(rgb(colors.row_border))
                .child(header);
            if !closed {
                let mut scripts = col().ml(px(14.)).border_l_1().border_color(rgb(colors.border)).mb_2();
                for (index, key, launch, status) in commands {
                    let item = state.command_row(index, key, launch, &status, cx);
                    scripts = scripts.child(state.with_logs(item, key, &self.side_scroll, window, cx));
                }
                folder = folder.child(scripts);
            }
            page = page.child(folder);
        }
        page
    }
}

fn folder_name(project: &Project, dir: &Path) -> String {
    let relative = project.relative(dir);
    if relative.as_os_str().is_empty() { crate::model::folder_name(dir) } else { relative.display().to_string() }
}

impl Launch {
    fn invocation(&self) -> String {
        if self.program == "/bin/sh" { self.description.clone() } else { format!("{} {}", self.program, self.args.join(" ")) }
    }
}

impl ProjectServers {
    fn command_row(&self, index: usize, key: &Key, launch: &Launch, status: &Status, cx: &mut Context<Workspace>) -> Div {
        let colors = palette(cx);
        let active = status.active();
        let showing_logs = self.logs.as_ref() == Some(key);
        let id: SharedString = format!("server:{}:{}:{}", key.dir.display(), key.custom, key.name).into();
        let invocation = launch.invocation();
        let tooltip = if launch.description == invocation { invocation.clone() } else { format!("{invocation}\n{}", launch.description) };
        let mut title = row()
            .gap_2()
            .child(one_line(key.name.clone(), 18.).flex_1().min_w_0().font_weight(FontWeight::MEDIUM).text_color(rgb(colors.text)));
        let subtitle = match status {
            Status::Starting | Status::Stopping => {
                title = title.child(spinner(colors));
                label(colors, if *status == Status::Starting { "Starting…" } else { "Stopping…" })
            }
            Status::Running(_) => row()
                .gap(px(5.))
                .child(div().size(px(6.)).rounded_full().bg(rgb(colors.green)))
                .child(label(colors, "Running").text_color(rgb(colors.green))),
            Status::Failed(_) => row()
                .gap_1()
                .text_color(rgb(colors.red))
                .child(icon(IconName::TriangleAlert).size(px(12.)))
                .child(label(colors, "Failed").text_color(rgb(colors.red))),
            Status::Stopped => one_line(launch.description.clone(), 16.)
                .mono_font()
                .text_size(px(crate::theme::scaled_mono(11.5)))
                .text_color(rgb(colors.muted)),
        };
        let mut line = row().px_2().py(px(6.)).gap_1().rounded(px(6.)).child(
            col()
                .flex_1()
                .min_w_0()
                .id(id.clone())
                .child(title)
                .child(subtitle)
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)),
        );

        if self.runs.contains_key(key) {
            line = line.child(
                row()
                    .id(SharedString::from(format!("logs-{id}")))
                    .debug_selector(move || format!("server-logs-{index}"))
                    .size(px(26.))
                    .justify_center()
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .text_color(rgb(if showing_logs { colors.blue } else { colors.muted }))
                    .when(showing_logs, |s| s.bg(rgb(colors.blue_tint)))
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(colors.text)))
                    .tooltip(|w, cx| Tooltip::new("Toggle logs").build(w, cx))
                    .child(icon(Glyph::Terminal))
                    .on_click(cx.listener({
                        let key = key.clone();
                        move |s, _, _, cx| {
                            let id = s.current_project().id;
                            if let Some(state) = s.project_servers.get_mut(&id) {
                                state.logs = (state.logs.as_ref() != Some(&key)).then(|| key.clone());
                                cx.notify();
                            }
                        }
                    })),
            );
        }
        let target = key.clone();
        let control = row()
            .id(SharedString::from(format!("control-{id}")))
            .debug_selector(move || format!("project-server-control-{index}"))
            .size(px(26.))
            .flex_shrink_0()
            .justify_center()
            .rounded(px(7.))
            .map(|button| {
                if active {
                    button.bg(rgb(colors.red_tint)).text_color(rgb(colors.red)).child(icon(Glyph::Stop).size(px(12.)))
                } else {
                    button.bg(rgb(colors.blue_tint)).text_color(rgb(colors.blue)).child(icon(Glyph::Play).size(px(13.)))
                }
            })
            .when(*status == Status::Stopping, |button| button.opacity(0.45))
            .when(*status != Status::Stopping, |button| {
                let tip = if active { format!("Stop {}", key.name) } else { format!("Start · {invocation}") };
                button
                    .cursor_pointer()
                    .hover(move |button| button.bg(rgb(if active { colors.red } else { colors.blue })).text_color(rgb(colors.primary_text)))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(move |s, _, _, cx| s.toggle_project_server(&target, cx)))
            });
        let mut item = col()
            .when(matches!(status, Status::Running(_)), |item| {
                item.debug_selector(move || format!("server-running-{index}"))
            })
            .when(*status == Status::Stopped && self.runs.contains_key(key), |item| {
                item.debug_selector(move || format!("server-stopped-{index}"))
            })
            .mx_1()
            .rounded(px(6.))
            .when(active || showing_logs, |item| item.bg(rgb(colors.background)).mb_1())
            .child(line.child(control).hover(|row| row.bg(rgb(colors.hover))));
        if let Status::Failed(message) = status {
            item = item.child(label(colors, message.clone()).px_2().pb_2().text_color(rgb(colors.red)));
        }
        item
    }

    fn with_logs(&self, item: Div, key: &Key, page: &ScrollHandle, window: &mut Window, cx: &mut Context<Workspace>) -> Div {
        let Some(run) = self.runs.get(key).filter(|_| self.logs.as_ref() == Some(key)) else {
            return item;
        };
        let colors = palette(cx);
        let scroll_key = SharedString::from(format!("server-output:{}:{}:{}", key.dir.display(), key.custom, key.name));
        let (scroll, swipe) = window.use_keyed_state(scroll_key, cx, |_, _| (ScrollHandle::new(), Rc::new(std::cell::Cell::new(Swipe::default())))).read(cx).clone();
        // One list per swipe: taken before either list's own handling, and kept from both.
        let (log, page, view) = (scroll.clone(), page.clone(), cx.entity_id());
        let wheel = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |e: &ScrollWheelEvent, phase, window, cx| {
                    let delta = e.delta.pixel_delta(window.line_height()).y;
                    if phase != DispatchPhase::Capture || delta == px(0.) || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    let mut state = swipe.get();
                    let mine = state.take(matches!(e.touch_phase, TouchPhase::Started), Instant::now(), can_move(log.offset().y, log.max_offset().height, delta));
                    swipe.set(state);
                    let list = if mine { &log } else { &page };
                    let at = list.offset();
                    list.set_offset(point(at.x, (at.y + delta).clamp(-list.max_offset().height, px(0.))));
                    cx.notify(view);
                    cx.stop_propagation();
                });
            },
        )
        .absolute()
        .inset_0();
        // Follow the process until the reader scrolls up to inspect earlier lines.
        if scroll.max_offset().height + scroll.offset().y <= px(2.) {
            scroll.scroll_to_bottom();
        }
        let bytes = run.output.lock().unwrap().iter().copied().collect::<Vec<_>>();
        let output = readable(&bytes);
        let recent = output.match_indices('\n').rev().nth(59).map_or(0, |(at, _)| at + 1);
        let text = if output.is_empty() { "No output yet.".into() } else { output[recent..].to_owned() };
        item.child(
            col()
                .border_t_1()
                .border_color(rgb(colors.border))
                .px_2()
                .pb_2()
                .debug_selector(|| "project-server-output".into())
                .child(
                    row()
                        .h(px(28.))
                        .child(label(colors, "Output").flex_1())
                        .child(icon_button("copy-server-output", IconName::Copy, "Copy output").xsmall().on_click(cx.listener(move |s, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(output.clone()));
                            s.show_toast("Output copied", None, None, cx);
                        })))
                        .child(
                            icon_button("expand-server-output", IconName::Maximize, "Open the log in a window")
                                .xsmall()
                                .debug_selector(|| "expand-server-output".into())
                                .on_click(cx.listener({
                                    let key = key.clone();
                                    move |s, _, window, cx| s.open_run_log(key.clone(), window, cx)
                                })),
                        ),
                )
                .child(
                    div().relative().child(wheel).child(
                        div()
                            .id("server-output-scroll")
                            .max_h(px(200.))
                            .pr_2()
                            .overflow_y_scroll()
                            .map(own_axis)
                            .track_scroll(&scroll)
                            .mono_font()
                            .text_size(px(crate::theme::scaled_mono(11.5)))
                            .line_height(relative(1.45))
                            .text_color(rgb(colors.code))
                            .child(text),
                    ).vertical_scrollbar(&scroll),
                ),
        )
    }
}

fn port_link(port: u16, colors: Palette, cx: &mut Context<Workspace>) -> Stateful<Div> {
    row()
        .id(("open-project-server-port", usize::from(port)))
        .gap_1()
        .h(px(22.))
        .flex_shrink_0()
        .cursor_pointer()
        .text_color(rgb(colors.blue))
        .text_size(px(crate::theme::scaled_mono(11.5)))
        .mono_font()
        .hover(|link| link.underline())
        .child(format!("localhost:{port}"))
        .child(icon(IconName::ExternalLink).size(px(11.)))
        .on_click(cx.listener(move |s, _, window, cx| {
            s.open_browser(Some(format!("http://localhost:{port}")), window, cx);
        }))
}

fn placeholder(colors: Palette, title: &'static str, detail: &'static str) -> Div {
    col()
        .items_center()
        .px_4()
        .py_6()
        .gap_2()
        .child(
            row()
                .size(px(40.))
                .rounded(px(12.))
                .justify_center()
                .mb_1()
                .bg(rgb(colors.blue_tint))
                .text_color(rgb(colors.blue))
                .child(icon(IconName::SquareTerminal).size(px(21.))),
        )
        .child(div().font_weight(FontWeight::MEDIUM).child(title))
        .child(label(colors, detail).max_w(px(300.)).text_center().line_height(relative(1.45)))
}

fn no_commands(colors: Palette, cx: &mut Context<Workspace>) -> Div {
    const EXAMPLE: &str = "{\n  \"Docs\": \"python3 -m http.server 8000\"\n}";
    placeholder(colors, "No server commands", "Add a dev script to package.json or define a command in the file below, then refresh.")
        .child(
            card(colors)
                .w_full()
                .max_w(px(320.))
                .mt_2()
                .child(
                    row()
                        .px_2()
                        .gap_1()
                        .h(px(30.))
                        .border_b_1()
                        .border_color(rgb(colors.border))
                        .child(icon(Glyph::Braces).size(px(13.)).text_color(rgb(colors.muted)))
                        .child(one_line(".chat/servers.json", 18.).flex_1().mono_font().text_size(px(crate::theme::scaled_mono(11.5))))
                        .child(icon_button("copy-server-example", IconName::Copy, "Copy example").xsmall().on_click(cx.listener(
                            |s, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(EXAMPLE.into()));
                                s.show_toast("Example copied", None, None, cx);
                            },
                        ))),
                )
                .child(
                    div()
                        .p_2()
                        .mono_font()
                        .line_height(relative(1.45))
                        .text_color(rgb(colors.code))
                        .text_size(px(crate::theme::scaled_mono(11.5)))
                        .child(EXAMPLE),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::{Key, Launch, ProjectServers, Run, SWIPE_PAUSE, Status, Swipe, can_move, discover, readable, start};
    use gpui::px;
    use std::{
        collections::BTreeMap,
        process::{Command as Process, Stdio},
        time::{Duration, Instant},
    };

    #[test]
    fn discovers_nested_scripts_and_explicit_commands() {
        let root =
            std::env::temp_dir().join(format!("chat-server-discovery-{}", std::process::id()));
        for dir in ["apps/web", "node_modules/example", ".chat"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let package =
            br#"{"scripts":{"dev":"vite","start:api":"node api.js","build":"vite build"}}"#;
        std::fs::write(root.join("apps/web/package.json"), package).unwrap();
        std::fs::write(root.join("node_modules/example/package.json"), package).unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(
            root.join(".chat/servers.json"),
            br#"{"Docs":"python3 -m http.server"}"#,
        )
        .unwrap();

        let (commands, errors) = discover(std::slice::from_ref(&root));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(commands.len(), 3);
        assert!(commands.values().any(|launch| launch.description == "vite"));
        let commands: BTreeMap<_, _> = commands
            .into_iter()
            .map(|(key, launch)| (key.name, launch.invocation()))
            .collect();
        assert_eq!(
            commands,
            BTreeMap::from([
                ("Docs".into(), "python3 -m http.server".into()),
                ("dev".into(), "pnpm run dev".into()),
                ("start:api".into(), "pnpm run start:api".into()),
            ])
        );
    }

    #[test]
    fn captures_output_and_stops_the_process_group() {
        let mut run = start(
            &Key {
                dir: std::env::temp_dir(),
                name: "test".into(),
                custom: true,
            },
            Launch {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "sleep 30 & printf '%s\\n' \"$!\"; wait".into()],
                description: "test".into(),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let child_pid = loop {
            let output: Vec<_> = run.output.lock().unwrap().iter().copied().collect();
            if let Some(pid) = std::str::from_utf8(&output)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "server did not print its child PID"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(matches!(run.status(), Status::Running(_)));
        run.stop();
        while run.status().active() {
            assert!(Instant::now() < deadline, "server did not stop");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(run.status(), Status::Stopped));
        assert!(
            !Process::new("/bin/kill")
                .args(["-0", &child_pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn reads_terminal_output_as_lines() {
        assert_eq!(readable(b"\x1b[32mready\x1b[0m in 120ms\r\n"), "ready in 120ms\n");
        assert_eq!(readable(b"10%\r50%\r100%\r\ndone"), "100%\ndone");
        assert_eq!(readable(b"\x1b]0;title\x07hix\x08 \x08\x08i!\r\r\n"), "hi!\n");
        assert_eq!(readable(b"\x1b[2J\x1b[H\x1b(Bplain\ttab"), "plain\ttab");
    }

    #[test]
    fn typed_keys_reach_the_server_on_its_terminal() {
        let mut run = start(
            &Key { dir: std::env::temp_dir(), name: "typing".into(), custom: true },
            Launch {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "[ -t 0 ] && echo tty; read line; echo \"got:$line\"; sleep 30".into()],
                description: "test".into(),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let output = |run: &Run| readable(&run.output.lock().unwrap().iter().copied().collect::<Vec<_>>());
        while !output(&run).contains("tty") {
            assert!(Instant::now() < deadline, "server has no terminal: {:?}", output(&run));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(run.send(b"hello\r".to_vec()));
        while !output(&run).contains("got:hello") {
            assert!(Instant::now() < deadline, "server didn't read the line: {:?}", output(&run));
            std::thread::sleep(Duration::from_millis(20));
        }
        // ⌃C interrupts it as at a terminal.
        assert!(run.send(vec![3]));
        while run.status().active() {
            assert!(Instant::now() < deadline, "⌃C didn't stop the server");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!run.send(b"late".to_vec()), "a stopped server takes no keys");
        run.stop();
    }

    /// The panel is drawn again only when this changes, so it must change
    /// with everything the panel shows and with nothing else.
    #[test]
    fn pulse_follows_what_the_panel_shows() {
        let key = Key { dir: std::env::temp_dir(), name: "pulse".into(), custom: true };
        let launch = Launch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "printf 'ready\\n'; sleep 30".into()],
            description: "pulse".into(),
        };
        let mut servers = ProjectServers::default();
        servers.runs.insert(key.clone(), start(&key, launch));
        let deadline = Instant::now() + Duration::from_secs(5);
        let wait = |servers: &ProjectServers, what: &str, done: &dyn Fn(&ProjectServers) -> bool| {
            while !done(servers) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait(&servers, "the server's first output", &|s| !s.runs[&key].output.lock().unwrap().is_empty());
        wait(&servers, "the server to run", &|s| matches!(s.runs[&key].status(), Status::Running(_)));
        // Running quietly: nothing to draw, however often it's asked.
        let running = servers.pulse(None);
        assert_eq!(servers.pulse(None), running);
        // Output counts only while its log is open: in the panel, in a window, or both (once).
        assert_eq!(running.1, 0);
        let windowed = servers.pulse(Some(&key));
        assert_ne!(windowed, running);
        servers.logs = Some(key.clone());
        let logging = servers.pulse(None);
        assert_eq!(logging, windowed);
        assert_eq!(servers.pulse(Some(&key)), logging);
        // A change of status always counts.
        servers.runs.get_mut(&key).unwrap().stop();
        assert_ne!(servers.pulse(None), logging);
        wait(&servers, "the server to stop", &|s| !s.runs[&key].status().active());
        let stopped = servers.pulse(None);
        assert!(matches!(stopped.0[..], [Status::Stopped]));
        assert_eq!(servers.pulse(None), stopped);
    }

    #[test]
    fn a_swipe_over_a_log_moves_one_list() {
        // A log following its end has nowhere to go down, and room to go up.
        assert!(!can_move(px(-300.), px(300.), px(-20.)));
        assert!(can_move(px(-300.), px(300.), px(20.)));
        assert!(!can_move(px(0.), px(300.), px(20.)));
        assert!(can_move(px(0.), px(300.), px(-20.)));
        assert!(!can_move(px(0.), px(0.), px(-20.)));

        let start = Instant::now();
        let mut swipe = Swipe::default();
        // The log's from the start, and still its own once it has reached its end.
        assert!(swipe.take(true, start, true));
        assert!(swipe.take(false, start + Duration::from_millis(16), false));
        // After a pause it's a new swipe: the panel's, as the log can't move.
        let later = start + Duration::from_millis(16) + SWIPE_PAUSE * 2;
        assert!(!swipe.take(false, later, false));
        // And the panel keeps it while the log passes under the pointer.
        assert!(!swipe.take(false, later + Duration::from_millis(16), true));
        assert!(swipe.take(true, later + Duration::from_millis(32), true));
    }
}
