//! The browser tab as an agent uses it, through the app's tool server: open a
//! page, reload it, look at it, read its console, run a script in it. Each
//! thread has a tab of its own once it opens one; until then it borrows the
//! project's last browser tab.
use super::browser::{BrowserView, Rect, crop, normalize, png_from_tiff};
use super::*;
use crate::worktree_tool::{Answer, BrowserCall, BrowserReply};
use futures::FutureExt;

/// How long a page may take to load before the agent hears it's still loading.
const LOAD_WAIT: Duration = Duration::from_secs(20);
/// How long a script may run.
const RUN_WAIT: Duration = Duration::from_secs(30);
/// Console lines given back at most.
const CONSOLE_SHOWN: usize = 200;
/// Errors listed after a load.
const LOAD_ERRORS: usize = 10;
/// Screenshots are taken this wide at most, in points: enough to read, light to send.
const SCREENSHOT_WIDTH: f64 = 1280.;

/// Wait for `future`, or give up after `limit`.
async fn within<T>(cx: &AsyncApp, limit: Duration, future: impl std::future::Future<Output = T>) -> Option<T> {
    let timer = cx.background_executor().timer(limit).fuse();
    let future = future.fuse();
    futures::pin_mut!(timer, future);
    futures::select! {
        value = future => Some(value),
        _ = timer => None,
    }
}

/// What a page has to say after loading: where it is, its title, and its errors.
fn load_report(browser: &BrowserView) -> String {
    let mut text = format!("Loaded {}", browser.url);
    if !browser.title.trim().is_empty() {
        text.push_str(&format!(" (“{}”)", browser.title.trim()));
    }
    text.push('.');
    let errors: Vec<&str> = browser.console.iter().filter(|l| l.level == "error").map(|l| l.text.as_str()).collect();
    if !errors.is_empty() {
        text.push_str(&format!("\n\n{} console error{}:", errors.len(), if errors.len() == 1 { "" } else { "s" }));
        for error in errors.iter().take(LOAD_ERRORS) {
            text.push_str(&format!("\n- {error}"));
        }
    }
    text
}

/// The console as the agent reads it, one line per entry.
pub(super) fn console_text(lines: &[(String, String)], errors_only: bool) -> String {
    let shown: Vec<String> = lines
        .iter()
        .filter(|(level, _)| !errors_only || level == "error")
        .map(|(level, text)| format!("[{level}] {text}"))
        .collect();
    if shown.is_empty() {
        return if errors_only { "No console errors since the page loaded." } else { "No console output since the page loaded." }.into();
    }
    let skipped = shown.len().saturating_sub(CONSOLE_SHOWN);
    let mut text = shown[skipped..].join("\n");
    if skipped > 0 {
        text = format!("({skipped} earlier lines left out)\n{text}");
    }
    text
}

/// Find an element for a screenshot: scroll it into view and say where it is.
fn locate_script(selector: &str) -> String {
    let selector = serde_json::to_string(selector).unwrap_or_default();
    format!(
        "const el = document.querySelector({selector});
         if (!el) throw new Error('Nothing matches ' + {selector});
         el.scrollIntoView({{block: 'center', inline: 'center'}});
         await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
         const r = el.getBoundingClientRect();
         return {{x: r.left, y: r.top, width: r.width, height: r.height, vw: innerWidth, vh: innerHeight}};"
    )
}

#[derive(serde::Deserialize)]
struct Located {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    vw: f64,
    vh: f64,
}

impl Workspace {
    /// An agent's browser call: done in the main window, answered on `answer`.
    pub(super) fn on_browser_call(&mut self, thread: usize, call: BrowserCall, answer: Answer, cx: &mut Context<Self>) {
        let Some(main) = self.main_window else {
            let _ = answer.send(BrowserReply::error("The app has no window open."));
            return;
        };
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let done = main.update(cx, |_, window, cx| {
                this.update(cx, |s, cx| s.browser_call(thread, call, answer.clone(), window, cx)).is_ok()
            });
            if !matches!(done, Ok(true)) {
                let _ = answer.send(BrowserReply::error("The app's window has closed."));
            }
        });
    }

    /// The project a thread belongs to, by the thread's id.
    fn thread_project(&self, thread: usize) -> Option<usize> {
        self.projects.iter().position(|p| p.threads.iter().any(|t| t.id == thread))
    }

    /// A project's tabs: the ones showing, or those put away with it.
    fn project_tabs(&mut self, project: usize) -> Option<&mut Vec<Tab>> {
        if project == self.project {
            return Some(&mut self.tabs);
        }
        let id = self.projects.get(project)?.id;
        self.views.get_mut(&id).map(|v| &mut v.tabs)
    }

    /// The page a thread's agent works with: its own tab, or else the project's
    /// last browser tab.
    fn agent_browser(&mut self, thread: usize, project: usize) -> Option<Entity<BrowserView>> {
        let own = self.agent_browsers.get(&thread).and_then(|id| self.browsers.get(id)).and_then(|b| b.as_ref().ok()).cloned();
        if own.is_some() {
            return own;
        }
        let tabs = self.project_tabs(project)?;
        let last = tabs.iter().rev().find_map(|t| match t.kind {
            TabKind::Browser(id) => Some(id),
            _ => None,
        })?;
        self.browsers.get(&last)?.as_ref().ok().cloned()
    }

    /// A new tab for the thread's agent, in its project: brought forward only
    /// when that thread is the one showing, so it never takes the screen from
    /// other work.
    fn new_agent_browser(&mut self, thread: usize, project: usize, url: &str, window: &mut Window, cx: &mut Context<Self>) -> Result<Entity<BrowserView>, String> {
        if self.project_tabs(project).is_none() {
            return Err("This thread's project isn't open in the app; ask the user to open it.".into());
        }
        let (roots, root) = (self.projects[project].roots(), self.projects[project].path.clone());
        let id = self.new_browser(url, roots, root, window, cx);
        let showing = project == self.project && self.current_thread().is_some_and(|t| t.id == thread);
        let tabs = self.project_tabs(project).expect("checked above");
        tabs.push(Tab { id, kind: TabKind::Browser(id), pinned: false, preview: false });
        let at = tabs.len() - 1;
        if showing {
            self.active = at;
        } else if let Some(Ok(browser)) = self.browsers.get(&id) {
            // Out of sight, but with room to lay the page out.
            browser.update(cx, |b, cx| {
                b.set_shown(false, cx);
                b.park(cx);
            });
        }
        self.agent_browsers.insert(thread, id);
        cx.notify();
        match self.browsers.get(&id) {
            Some(Ok(browser)) => Ok(browser.clone()),
            Some(Err(why)) => Err(format!("Couldn't open a browser tab: {why}")),
            None => Err("Couldn't open a browser tab.".into()),
        }
    }

    /// Load `url` in the thread's tab, or a new one: the page it's in.
    fn agent_open(&mut self, thread: usize, project: usize, url: &str, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) -> Result<Entity<BrowserView>, String> {
        match self.agent_browser(thread, project).filter(|_| !new_tab) {
            Some(browser) => {
                // Taken as this thread's own from now on.
                if let Some((id, _)) = self.browsers.iter().find(|(_, b)| b.as_ref().ok() == Some(&browser)) {
                    self.agent_browsers.insert(thread, *id);
                }
                browser.update(cx, |b, cx| b.load(url, window, cx));
                Ok(browser)
            }
            None => self.new_agent_browser(thread, project, url, window, cx),
        }
    }

    /// The canvas tools: make a canvas, open one, picture one.
    fn canvas_call(&mut self, thread: usize, project: usize, call: BrowserCall, answer: Answer, window: &mut Window, cx: &mut Context<Self>) {
        let fail = |why: String| {
            let _ = answer.send(BrowserReply::error(why));
        };
        let Some(root) = self.projects[project].path.clone() else {
            return fail("This thread's project has no folder for a canvas.".into());
        };
        let roots = self.projects[project].roots();
        let shown_as = |dir: &Path| dir.strip_prefix(&root).map(|d| d.display().to_string()).unwrap_or_else(|_| dir.display().to_string());
        let find = |which: &str| {
            crate::canvas::find(&root, which).ok_or_else(|| {
                let names: Vec<String> = crate::canvas::list(&root).into_iter().map(|(folder, _)| folder).collect();
                if names.is_empty() {
                    format!("There's no canvas {which:?} in this project, nor any other; use canvas_create.")
                } else {
                    format!("There's no canvas {which:?}. This project's canvases: {}.", names.join(", "))
                }
            })
        };
        match call {
            BrowserCall::CanvasCreate { name, platform } => {
                let platform = if platform == "web" { crate::canvas::Platform::Web } else { crate::canvas::Platform::Mobile };
                let dir = match crate::canvas::create(&root, &name, platform) {
                    Ok(dir) => dir,
                    Err(e) => return fail(format!("Couldn't make the canvas: {e}")),
                };
                let url = super::served::local_url(&dir) + "/";
                let browser = match self.agent_open(thread, project, &url, false, window, cx) {
                    Ok(b) => b,
                    Err(why) => return fail(why),
                };
                let about = crate::canvas::describe(&dir, &shown_as(&dir));
                cx.spawn(async move |_, cx| {
                    if let Ok(loaded) = cx.update_entity(&browser, |b, _| b.loaded()) {
                        within(cx, LOAD_WAIT, loaded).await;
                    }
                    let text = format!(
                        "Made the canvas; it's open beside the chat.\n\n{about}\n\nFollow this framework for everything on it:\n\n{}",
                        crate::canvas::RULES
                    );
                    let _ = answer.send(BrowserReply::text(text));
                })
                .detach();
            }
            BrowserCall::CanvasOpen { canvas } => {
                let dir = match find(&canvas) {
                    Ok(dir) => dir,
                    Err(why) => return fail(why),
                };
                let url = super::served::local_url(&dir) + "/";
                let browser = match self.agent_open(thread, project, &url, false, window, cx) {
                    Ok(b) => b,
                    Err(why) => return fail(why),
                };
                let shown = shown_as(&dir);
                cx.spawn(async move |_, cx| {
                    if let Ok(loaded) = cx.update_entity(&browser, |b, _| b.loaded()) {
                        within(cx, LOAD_WAIT, loaded).await;
                    }
                    // Described once it's open, so it's as current as what the user sees.
                    let _ = answer.send(BrowserReply::text(crate::canvas::describe(&dir, &shown)));
                })
                .detach();
            }
            BrowserCall::CanvasScreenshot { canvas, artboard } => {
                let open = self.agent_browser(thread, project);
                let dir = match canvas {
                    Some(which) => find(&which),
                    None => open
                        .as_ref()
                        .and_then(|b| b.read(cx).canvas_dir())
                        .ok_or_else(|| "No canvas is open in this thread's browser tab; say which canvas.".to_string()),
                };
                let dir = match dir {
                    Ok(dir) => dir,
                    Err(why) => return fail(why),
                };
                match artboard {
                    Some(id) => {
                        let board = match crate::canvas::load(&dir) {
                            Ok(c) => c,
                            Err(why) => return fail(why),
                        };
                        let Some(a) = board.artboards.iter().find(|a| a.id == id) else {
                            let ids: Vec<&str> = board.artboards.iter().map(|a| a.id.as_str()).collect();
                            return fail(format!("There's no artboard {id:?}; this canvas has {}.", ids.join(", ")));
                        };
                        let Some(file) = crate::canvas::inside(&dir, &a.file).filter(|f| f.is_file()) else {
                            return fail(format!("{} doesn't exist yet.", a.file));
                        };
                        let frame = board.frame_of(a);
                        let url = super::served::local_url(&file);
                        let page = match self.offscreen_page(&url, roots, (frame.width, frame.height), window, cx) {
                            Ok(page) => page,
                            Err(why) => return fail(format!("Couldn't render the screen: {why}")),
                        };
                        let what = format!("{} ({}, {}×{})", a.name, frame.name, frame.width, frame.height);
                        cx.spawn(async move |_, cx| {
                            if let Ok(loaded) = cx.update_entity(&page, |b, _| b.loaded()) {
                                within(cx, LOAD_WAIT, loaded).await;
                            }
                            // Fonts and styles settle after the load.
                            cx.background_executor().timer(Duration::from_millis(300)).await;
                            let reply = picture_reply(&page, None, Some(frame.width), format!("Screenshot of {what}."), cx).await;
                            let _ = answer.send(reply);
                            drop(page);
                        })
                        .detach();
                    }
                    None => {
                        let url = super::served::local_url(&dir) + "/";
                        let showing = open.as_ref().is_some_and(|b| b.read(cx).canvas_dir().as_deref() == dir.canonicalize().ok().as_deref());
                        let browser = match open.filter(|_| showing) {
                            Some(b) => b,
                            None => match self.agent_open(thread, project, &url, false, window, cx) {
                                Ok(b) => b,
                                Err(why) => return fail(why),
                            },
                        };
                        let shown = shown_as(&dir);
                        cx.spawn(async move |_, cx| {
                            if let Ok(loaded) = cx.update_entity(&browser, |b, _| b.loaded()) {
                                within(cx, LOAD_WAIT, loaded).await;
                            }
                            // The whole board in view, screens loaded and arrows drawn.
                            cx.background_executor().timer(Duration::from_millis(600)).await;
                            if let Ok(fitted) = cx.update_entity(&browser, |b, cx| b.run("document.getElementById('fit')?.click(); await new Promise((r) => setTimeout(r, 300)); return 1", cx)) {
                                within(cx, RUN_WAIT, fitted).await;
                            }
                            let width = cx.read_entity(&browser, |b, cx| b.webview.read(cx).bounds().size.width.to_f64()).ok().filter(|w| *w > 1.).map(|w| w.min(SCREENSHOT_WIDTH));
                            let reply = picture_reply(&browser, None, width, format!("Screenshot of the board of {shown}."), cx).await;
                            let _ = answer.send(reply);
                        })
                        .detach();
                    }
                }
            }
            _ => fail("Not a canvas call.".into()),
        }
    }

    fn browser_call(&mut self, thread: usize, call: BrowserCall, answer: Answer, window: &mut Window, cx: &mut Context<Self>) {
        let reply = |answer: &Answer, reply: BrowserReply| {
            let _ = answer.send(reply);
        };
        let Some(project) = self.thread_project(thread) else {
            return reply(&answer, BrowserReply::error("This thread isn't in the app anymore."));
        };
        if let BrowserCall::CanvasCreate { .. } | BrowserCall::CanvasOpen { .. } | BrowserCall::CanvasScreenshot { .. } = call {
            return self.canvas_call(thread, project, call, answer, window, cx);
        }
        let existing = self.agent_browser(thread, project);
        let browser = match (&call, existing) {
            (BrowserCall::Open { url, new_tab }, _) => {
                let root = self.projects[project].path.clone();
                let url = normalize(url, root.as_deref());
                match self.agent_open(thread, project, &url, *new_tab, window, cx) {
                    Ok(browser) => browser,
                    Err(why) => return reply(&answer, BrowserReply::error(why)),
                }
            }
            (_, Some(browser)) => browser,
            (_, None) => return reply(&answer, BrowserReply::error("No page is open; use browser_open first.")),
        };
        cx.spawn(async move |_, cx| {
            let outcome = run_call(&browser, call, cx).await;
            let _ = answer.send(outcome);
        })
        .detach();
    }
}

/// A picture of a page, or of `rect` in it, as the agent receives it.
async fn picture_reply(browser: &Entity<BrowserView>, rect: Option<Rect>, width: Option<f64>, text: String, cx: &mut AsyncApp) -> BrowserReply {
    let Ok(taken) = cx.update_entity(browser, |b, cx| b.picture(rect, width, cx)) else { return BrowserReply::error("The page has closed.") };
    let Some(Ok(Some(tiff))) = within(cx, LOAD_WAIT, taken).await else {
        return BrowserReply::error("WebKit couldn't take a picture of the page.");
    };
    let Some(png) = cx.background_executor().spawn(async move { png_from_tiff(&tiff) }).await else {
        return BrowserReply::error("Couldn't read the picture WebKit took.");
    };
    use base64::Engine;
    BrowserReply { text, image: Some(base64::engine::general_purpose::STANDARD.encode(png)), error: false }
}

/// Do a call on a page and say how it went.
async fn run_call(browser: &Entity<BrowserView>, call: BrowserCall, cx: &mut AsyncApp) -> BrowserReply {
    match call {
        BrowserCall::Open { .. } | BrowserCall::Reload => {
            if matches!(call, BrowserCall::Reload) && cx.update_entity(browser, |b, cx| b.reload_page(cx)).is_err() {
                return BrowserReply::error("The page has closed.");
            }
            let Ok(loaded) = cx.update_entity(browser, |b, _| b.loaded()) else { return BrowserReply::error("The page has closed.") };
            let finished = within(cx, LOAD_WAIT, loaded).await.is_some();
            // WebKit may tell the title after the load: ask the page.
            if finished && let Ok(title) = cx.update_entity(browser, |b, cx| b.run("return document.title", cx)) {
                if let Some(Ok((true, title))) = within(cx, Duration::from_secs(2), title).await {
                    let _ = cx.update_entity(browser, |b, _| b.title = title);
                }
            }
            let report = cx.read_entity(browser, |b, _| load_report(b)).unwrap_or_default();
            if finished {
                BrowserReply::text(report)
            } else {
                BrowserReply::text(format!("Still loading after {}s. {report}", LOAD_WAIT.as_secs()))
            }
        }
        BrowserCall::Console { errors_only, clear } => cx
            .update_entity(browser, |b, _| {
                let lines: Vec<(String, String)> = b.console.iter().map(|l| (l.level.clone(), l.text.clone())).collect();
                if clear {
                    b.console.clear();
                }
                BrowserReply::text(console_text(&lines, errors_only))
            })
            .unwrap_or_else(|_| BrowserReply::error("The page has closed.")),
        BrowserCall::Eval { script } => {
            let Ok(result) = cx.update_entity(browser, |b, cx| b.run(&script, cx)) else { return BrowserReply::error("The page has closed.") };
            match within(cx, RUN_WAIT, result).await {
                Some(Ok((true, value))) => BrowserReply::text(value),
                Some(Ok((false, error))) => BrowserReply::error(format!("The script threw: {error}")),
                Some(Err(_)) => BrowserReply::error("The page went away before the script finished."),
                None => BrowserReply::error(format!(
                    "No result after {}s: the script didn't parse, or never finished.",
                    RUN_WAIT.as_secs()
                )),
            }
        }
        BrowserCall::CanvasCreate { .. } | BrowserCall::CanvasOpen { .. } | BrowserCall::CanvasScreenshot { .. } => BrowserReply::error("Not a page call."),
        BrowserCall::Screenshot { selector } => {
            let (rect, what) = match &selector {
                None => (None, "the page".to_string()),
                Some(selector) => {
                    let Ok(result) = cx.update_entity(browser, |b, cx| b.run(&locate_script(selector), cx)) else {
                        return BrowserReply::error("The page has closed.");
                    };
                    match within(cx, RUN_WAIT, result).await {
                        Some(Ok((true, json))) => match serde_json::from_str::<Located>(&json) {
                            Ok(at) => {
                                let annotation = super::browser::Annotation {
                                    rect: Rect { x: at.x, y: at.y, width: at.width, height: at.height },
                                    viewport: super::browser::Size { width: at.vw, height: at.vh },
                                    ..Default::default()
                                };
                                (Some(crop(&annotation)), format!("`{selector}` ({:.0}×{:.0})", at.width, at.height))
                            }
                            Err(_) => return BrowserReply::error("Couldn't tell where the element is."),
                        },
                        Some(Ok((false, error))) => return BrowserReply::error(error),
                        _ => return BrowserReply::error("Couldn't find the element in time."),
                    }
                }
            };
            // The whole view is scaled down to save the agent's context; an element is kept sharp.
            let width = match rect {
                // The page's own width: a preset's screen may be drawn scaled down.
                None => cx
                    .read_entity(browser, |b, cx| {
                        let view = b.webview.read(cx);
                        view.bounds().size.width.to_f64() / view.scale()
                    })
                    .ok()
                    .map(|w| w.min(SCREENSHOT_WIDTH)),
                Some(_) => None,
            };
            let Ok(taken) = cx.update_entity(browser, |b, cx| b.picture(rect, width, cx)) else { return BrowserReply::error("The page has closed.") };
            let Some(Ok(Some(tiff))) = within(cx, LOAD_WAIT, taken).await else {
                return BrowserReply::error("WebKit couldn't take a picture of the page.");
            };
            let png = cx.background_executor().spawn(async move { png_from_tiff(&tiff) }).await;
            let Some(png) = png else { return BrowserReply::error("Couldn't read the picture WebKit took.") };
            use base64::Engine;
            let url = cx.read_entity(browser, |b, _| b.url.clone()).unwrap_or_default();
            BrowserReply {
                text: format!("Screenshot of {what} at {url}."),
                image: Some(base64::engine::general_purpose::STANDARD.encode(png)),
                error: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::console_text;

    #[test]
    fn reads_out_the_console() {
        let lines = vec![("log".to_string(), "ready".to_string()), ("error".to_string(), "boom".to_string())];
        assert_eq!(console_text(&lines, false), "[log] ready\n[error] boom");
        assert_eq!(console_text(&lines, true), "[error] boom");
        assert_eq!(console_text(&[], true), "No console errors since the page loaded.");
        let many: Vec<_> = (0..205).map(|n| ("log".to_string(), n.to_string())).collect();
        assert!(console_text(&many, false).starts_with("(5 earlier lines left out)\n[log] 5\n"));
    }
}
