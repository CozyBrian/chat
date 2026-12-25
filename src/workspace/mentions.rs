//! Files and symbols in the composer. A mention is a chip in the composer's
//! text, drawn with the file's icon and name and replaced by its path (or the
//! snippet it stands for) when the message is sent. Typing `@` offers the
//! project's files and symbols to mention.
use super::{ui::*, *};
use crate::icons::Glyph;
use gpui_component::{
    IconName, IconNamed,
    input::{Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp},
};
use super::composer::doc::OBJ;
/// Suggestions shown at once.
const SHOWN: usize = 50;
/// Files the index reads symbols from, and how large each may be.
const SYMBOL_FILES: usize = 4000;
const SYMBOL_FILE_SIZE: u64 = 256 * 1024;
/// How long an index is trusted before it is built again.
const STALE: Duration = Duration::from_secs(30);

/// The icon for a path, by what kind of file it is.
pub(super) fn icon_path(path: &Path, dir: bool) -> SharedString {
    if dir {
        return IconName::Folder.path();
    }
    super::file_kind::file_kind(path).0
}

/// A mention of `label`, sending `sent` in its place.
pub(super) fn mention(label: &str, sent: String, icon: SharedString) -> FileMention {
    FileMention { label: label.to_string(), reference: sent.clone(), sent, icon, image: None }
}

/// How a path is sent to the agent: relative to the project where it can be.
pub(super) fn sent_path(path: &Path, root: Option<&Path>) -> String {
    let shown = root
        .and_then(|root| path.strip_prefix(root).ok())
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(path);
    format!("@{}", shown.to_string_lossy())
}

pub(super) fn path_mention(path: &Path, root: Option<&Path>) -> FileMention {
    let label = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    FileMention { image: image_at(path), ..mention(&label, sent_path(path, root), icon_path(path, path.is_dir())) }
}

/// `path`, if it's a picture worth previewing.
pub(super) fn image_at(path: &Path) -> Option<PathBuf> {
    crate::agent::is_image(&path.to_string_lossy()).then(|| path.to_path_buf())
}

/// A mention standing for a snippet: drawn as `label`, kept in the transcript as
/// `reference`, and sending `body` to the agent.
pub(super) fn snippet(label: &str, reference: String, body: String, icon: SharedString) -> FileMention {
    FileMention { reference, sent: body, ..mention(label, String::new(), icon) }
}

/// `text` fenced as a code block, with a fence longer than any backtick run inside.
pub(super) fn code_block(lang: &str, text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}{lang}\n{}\n{fence}", text.trim_end_matches('\n'))
}

/// `name:12-30`, or `name:12` for one line.
pub(super) fn lines_label(name: &str, first: usize, last: usize) -> String {
    if first == last { format!("{name}:{first}") } else { format!("{name}:{first}-{last}") }
}

/// Text selected in the transcript, quoted. The chip shows how it starts.
pub(super) fn quote_mention(text: &str) -> FileMention {
    const SHOWN: usize = 28;
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let mut label: String = first.chars().take(SHOWN).collect();
    if first.chars().count() > SHOWN || text.trim().lines().count() > 1 {
        label = format!("{}…", label.trim_end());
    }
    let quoted = text.trim_matches('\n').lines().map(|l| if l.is_empty() { ">".to_string() } else { format!("> {l}") }).collect::<Vec<_>>().join("\n");
    snippet(&format!("“{label}”"), "quote".into(), format!("\n\n{quoted}\n\n"), Glyph::Message.path())
}

pub(super) use chat_widgets::mention::{ABOUT, Comment};

/// `base` (a quote's or lines' chip) with `text` said about it: drawn the same,
/// sending what it quotes and then the comment, and keeping the comment.
pub(super) fn comment_mention(base: FileMention, about: &str, text: &str, span: Option<(super::select::Point2, super::select::Point2)>) -> FileMention {
    let mut about: String = about.trim().to_string();
    if about.chars().count() > ABOUT {
        about = about.chars().take(ABOUT).collect::<String>().trim_end().to_string() + "…";
    }
    let text = text.trim();
    let comment = Comment { about, text: text.to_string(), span };
    FileMention {
        sent: format!("{}\n\n{text}\n\n", base.sent.trim_end()),
        reference: comment.reference(),
        ..base
    }
}

/// Lines of a file, by their 1-based numbers.
pub(super) fn file_lines_mention(path: &Path, root: Option<&Path>, first: usize, last: usize, text: &str) -> FileMention {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    let at = sent_path(path, root);
    let reference = lines_label(&at, first, last);
    let lang = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let body = format!("\n\n{reference}\n{}\n\n", code_block(lang, text));
    snippet(&lines_label(&name, first, last), reference, body, icon_path(path, false))
}

/// Rows of a diff, already marked `+`, `-` or ` `. `lines` are the numbers the
/// rows cover, new-side where there are any.
pub(super) fn diff_lines_mention(path: &Path, root: Option<&Path>, lines: Option<(usize, usize)>, diff: &str) -> FileMention {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    let at = sent_path(path, root);
    let (label, reference) = match lines {
        Some((first, last)) => (lines_label(&name, first, last), lines_label(&at, first, last)),
        None => (name.to_string(), at),
    };
    let body = format!("\n\n{reference} (diff)\n{}\n\n", code_block("diff", diff));
    snippet(&label, reference, body, Glyph::FileDiff.path())
}

/// The `@query` being typed before the cursor: where its `@` is, and the query.
fn query_at(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    if query.chars().any(char::is_whitespace) {
        return None;
    }
    // An `@` inside a word, as in an email address, isn't a mention.
    let prev = before[..at].chars().next_back();
    prev.is_none_or(|c| c.is_whitespace() || c == '(' || c == OBJ).then_some((at, query))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Dir,
    Symbol(&'static str),
}

/// Something that can be mentioned.
pub(super) struct Candidate {
    pub label: String,
    pub detail: String,
    pub sent: String,
    pub path: PathBuf,
    pub kind: Kind,
    /// Lowercased text matched against, and where its last component starts.
    search: String,
    base: usize,
    depth: usize,
}

pub(super) struct Index {
    /// The project's main folder (`None` for chats): indexes move as projects are reordered.
    pub project: Option<PathBuf>,
    pub built: Instant,
    pub items: Vec<Candidate>,
}

/// Files under `root`: what Git tracks or would, or a plain walk outside a repository.
pub(super) fn files_in(root: &Path) -> Vec<PathBuf> {
    let listed = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .output()
        .ok()
        .filter(|o| o.status.success());
    if let Some(out) = listed {
        return out
            .stdout
            .split(|b| *b == 0)
            .filter(|b| !b.is_empty())
            .map(|b| root.join(String::from_utf8_lossy(b).as_ref()))
            .collect();
    }
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            if SKIPPED.contains(&name.to_string_lossy().as_ref()) {
                continue;
            }
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(_) => out.push(entry.path()),
                Err(_) => {}
            }
            if out.len() > 20_000 {
                return out;
            }
        }
    }
    out
}

/// Declarations worth mentioning, found line by line: name, kind, line number.
fn symbols(text: &str) -> Vec<(String, &'static str, usize)> {
    const PREFIXES: &[&str] = &[
        "pub(crate) ", "pub(super) ", "pub ", "export default ", "export ", "async ", "static ", "public ", "private ",
        "protected ", "abstract ", "unsafe ", "final ", "open ", "internal ",
    ];
    const KEYWORDS: &[(&str, &str)] = &[
        ("fn ", "fn"),
        ("struct ", "struct"),
        ("enum ", "enum"),
        ("trait ", "trait"),
        ("type ", "type"),
        ("class ", "class"),
        ("interface ", "interface"),
        ("def ", "def"),
        ("function ", "function"),
        ("func ", "func"),
        ("protocol ", "protocol"),
    ];
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let mut rest = line.trim_start();
        // Deeply nested lines are rarely declarations anyone names.
        if line.len() - rest.len() > 8 {
            continue;
        }
        while let Some(stripped) = PREFIXES.iter().find_map(|p| rest.strip_prefix(p)) {
            rest = stripped;
        }
        for (keyword, kind) in KEYWORDS {
            if let Some(after) = rest.strip_prefix(keyword) {
                let name: String = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').collect();
                if !name.is_empty() {
                    out.push((name, *kind, n + 1));
                }
                break;
            }
        }
    }
    out
}

/// Everything in the project's folders that can be mentioned.
fn build(roots: &[PathBuf], primary: Option<&Path>) -> Vec<Candidate> {
    let several = roots.len() > 1;
    let mut items = Vec::new();
    let mut dirs = std::collections::BTreeSet::new();
    let mut code_files = 0;
    for root in roots {
        let prefix = if several { Some(crate::model::folder_name(root)) } else { None };
        let shown = |path: &Path| {
            let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned();
            match &prefix {
                Some(p) => format!("{p}/{rel}"),
                None => rel,
            }
        };
        for file in files_in(root) {
            let rel = shown(&file);
            for dir in file.parent().into_iter().flat_map(Path::ancestors) {
                if dir.starts_with(root) && dir != root.as_path() {
                    dirs.insert((dir.to_path_buf(), shown(dir)));
                } else {
                    break;
                }
            }
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if code_files < SYMBOL_FILES
                && syntax::language(&file.to_string_lossy()).is_some()
                && std::fs::metadata(&file).is_ok_and(|m| m.len() <= SYMBOL_FILE_SIZE)
            {
                code_files += 1;
                if let Ok(text) = std::fs::read_to_string(&file) {
                    for (symbol, kind, line) in symbols(&text) {
                        items.push(Candidate {
                            search: symbol.to_lowercase(),
                            base: 0,
                            depth: 0,
                            sent: format!("`{symbol}` ({}:{line})", sent_path(&file, primary)),
                            detail: format!("{rel}:{line}"),
                            label: symbol,
                            path: file.clone(),
                            kind: Kind::Symbol(kind),
                        });
                    }
                }
            }
            items.push(Candidate {
                base: rel.len() - name.len(),
                depth: rel.matches('/').count(),
                search: rel.to_lowercase(),
                detail: rel.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default(),
                sent: sent_path(&file, primary),
                label: name,
                path: file,
                kind: Kind::File,
            });
        }
    }
    for (dir, rel) in dirs {
        let name = crate::model::folder_name(&dir);
        items.push(Candidate {
            base: rel.len() - name.len(),
            depth: rel.matches('/').count(),
            search: rel.to_lowercase(),
            detail: rel.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default(),
            sent: sent_path(&dir, primary),
            label: name,
            path: dir,
            kind: Kind::Dir,
        });
    }
    items
}

/// How well `query` matches: its characters in order, scored up for runs and
/// for landing on the file name. `None` when they aren't all there.
fn score(query: &[char], item: &Candidate) -> Option<i32> {
    let mut score = 0;
    let mut last: Option<usize> = None;
    let mut chars = item.search.char_indices();
    for q in query {
        let (i, _) = chars.by_ref().find(|(_, c)| c == q)?;
        if last.is_some_and(|l| i == l + 1) {
            score += 8;
        }
        if i >= item.base {
            score += 4;
        }
        if i == item.base {
            score += 12;
        }
        last = Some(i);
    }
    if item.search[item.base..].starts_with(&query.iter().collect::<String>()) {
        score += 30;
    }
    // Symbols are many; files and folders come first on a tie.
    if matches!(item.kind, Kind::Symbol(_)) {
        score -= 6;
    }
    Some(score - item.search.len() as i32 / 8 - item.depth as i32)
}

impl Workspace {
    pub(super) fn observe_mention_draft(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.composer, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change | InputEvent::Blur) {
                s.mention_selected = 0;
                s.mention_scroll.set_offset(point(px(0.), px(0.)));
                s.mention_dismissed = false;
                let input = s.composer.read(cx);
                if query_at(input.value(), input.cursor()).is_some() {
                    s.ensure_mention_index(cx);
                }
                cx.notify();
            }
        })
        .detach();
    }

    /// The `@query` before the cursor, when one is being typed: its `@` (bytes) and the query.
    fn mention_query(&self, window: &Window, cx: &App) -> Option<(usize, String)> {
        let input = self.composer.read(cx);
        if self.mention_dismissed || self.popup.is_some() || !input.is_focused(window) {
            return None;
        }
        query_at(input.value(), input.cursor()).map(|(at, q)| (at, q.to_string()))
    }

    /// Build the project's index in the background, unless a fresh one is there.
    pub(super) fn ensure_mention_index(&mut self, cx: &mut Context<Self>) {
        let fresh = self.mention_index.as_ref().is_some_and(|i| i.project == self.current_project().path && i.built.elapsed() < STALE);
        if fresh || self.mention_indexing {
            return;
        }
        let roots = self.current_project().roots();
        let primary = self.current_project().path.clone();
        let project = primary.clone();
        self.mention_indexing = true;
        cx.spawn(async move |this, cx| {
            let items = cx.background_executor().spawn(async move { build(&roots, primary.as_deref()) }).await;
            let _ = this.update(cx, |s, cx| {
                s.mention_indexing = false;
                s.mention_index = Some(Rc::new(Index { project, built: Instant::now(), items }));
                cx.notify();
            });
        })
        .detach();
    }

    /// What matches the query, best first. With no query, the files nearest the top.
    fn mention_matches(&self, query: &str) -> Vec<&Candidate> {
        let Some(index) = self.mention_index.as_ref().filter(|i| i.project == self.current_project().path) else {
            return Vec::new();
        };
        let query: Vec<char> = query.to_lowercase().chars().collect();
        if query.is_empty() {
            let mut files: Vec<&Candidate> = index.items.iter().filter(|c| !matches!(c.kind, Kind::Symbol(_))).collect();
            files.sort_by(|a, b| (a.depth, a.kind == Kind::File, &a.search).cmp(&(b.depth, b.kind == Kind::File, &b.search)));
            files.truncate(SHOWN);
            return files;
        }
        let mut ranked: Vec<(i32, &Candidate)> = index.items.iter().filter_map(|c| score(&query, c).map(|s| (s, c))).collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.search.len().cmp(&b.1.search.len())));
        ranked.into_iter().take(SHOWN).map(|(_, c)| c).collect()
    }

    /// Files (not folders or symbols) whose path matches `query`, best first.
    pub(super) fn file_matches(&self, query: &str, limit: usize) -> Vec<&Candidate> {
        let Some(index) = self.mention_index.as_ref().filter(|i| i.project == self.current_project().path) else {
            return Vec::new();
        };
        let query: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        let mut ranked: Vec<(i32, &Candidate)> =
            index.items.iter().filter(|c| c.kind == Kind::File).filter_map(|c| score(&query, c).map(|s| (s, c))).collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.search.len().cmp(&b.1.search.len())));
        ranked.into_iter().take(limit).map(|(_, c)| c).collect()
    }

    fn accept_mention(&mut self, pick: Option<usize>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((at, query)) = self.mention_query(window, cx) else { return false };
        let matches = self.mention_matches(&query);
        let Some(item) = matches.get(pick.unwrap_or(self.mention_selected).min(matches.len().saturating_sub(1))) else {
            return false;
        };
        let added = FileMention {
            image: (item.kind == Kind::File).then(|| image_at(&item.path)).flatten(),
            ..mention(&item.label, item.sent.clone(), match item.kind {
                Kind::Symbol(_) => Glyph::Braces.path(),
                Kind::Dir => icon_path(&item.path, true),
                Kind::File => icon_path(&item.path, false),
            })
        };
        let mut chip = super::composer::Draft::chip(added);
        chip.push_text(" ");
        self.composer.update(cx, |input, cx| {
            let range = at..input.cursor();
            input.replace(range, chip, cx);
            input.focus(window, cx);
        });
        self.mention_dismissed = true;
        cx.notify();
        true
    }

    /// The composer with, while `@` is being typed, the list of files and
    /// symbols to mention above it.
    pub(super) fn with_mention_menu(&self, composer: Div, colors: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let Some((_, query)) = self.mention_query(window, cx) else {
            return composer;
        };
        let matches = self.mention_matches(&query);
        let active = self.mention_selected.min(matches.len().saturating_sub(1));
        let mut rows = col().id("mention-rows").max_h(px(260.)).overflow_y_scroll().map(own_axis).track_scroll(&self.mention_scroll);
        if matches.is_empty() {
            rows = rows.child(
                row().h(px(28.)).px_2().gap_2().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted)).map(|s| {
                    if self.mention_index.as_ref().is_none_or(|i| i.project != self.current_project().path) {
                        s.child(spinner(colors)).child("Indexing files…")
                    } else {
                        s.child("No matching files or symbols")
                    }
                }),
            );
        }
        for (i, item) in matches.iter().enumerate() {
            let icon_el = match item.kind {
                Kind::Symbol(_) => icon(Glyph::Braces),
                Kind::Dir => icon(IconName::Folder),
                Kind::File => icon(gpui_component::Icon::empty().path(icon_path(&item.path, false))),
            };
            rows = rows.child(
                row()
                    .id(("mention", i))
                    .h(px(28.))
                    .flex_shrink_0()
                    .px_2()
                    .gap_2()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(i == active, |r| r.bg(rgb(colors.selected)))
                    .hover(|r| r.bg(rgb(colors.popover_hover)))
                    .child(icon_el.size(px(13.)).text_color(rgb(if matches!(item.kind, Kind::Symbol(_)) { colors.blue } else { colors.muted })))
                    .child(
                        line_with_detail(
                            item.label.clone(),
                            (!item.detail.is_empty()).then(|| (SharedString::from(item.detail.clone()), Hsla::from(rgb(colors.quiet)))),
                            18.,
                        )
                        .flex_1()
                        .min_w_0()
                        .when(matches!(item.kind, Kind::Symbol(_)), |s| s.mono_font().text_size(px(crate::theme::mono_size()))),
                    )
                    .when_some(if let Kind::Symbol(kind) = item.kind { Some(kind) } else { None }, |s, kind| {
                        s.child(label(colors, kind).text_size(px(crate::theme::scaled_ui(11.))))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, window, cx| {
                            cx.stop_propagation();
                            s.accept_mention(Some(i), window, cx);
                        }),
                    ),
            );
        }
        let count = matches.len();
        let menu = col()
            .id("mentions")
            .occlude()
            .p_1()
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(10.))
            .shadow_lg()
            .text_color(rgb(colors.text))
            .child(rows);
        composer
            .relative()
            .capture_action(cx.listener(move |s, _: &MoveDown, _, cx| {
                if count > 0 {
                    s.mention_selected = (s.mention_selected.min(count - 1) + 1) % count;
                    s.mention_scroll.scroll_to_item(s.mention_selected);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .capture_action(cx.listener(move |s, _: &MoveUp, _, cx| {
                if count > 0 {
                    s.mention_selected = (s.mention_selected.min(count - 1) + count - 1) % count;
                    s.mention_scroll.scroll_to_item(s.mention_selected);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .capture_action(cx.listener(|s, action: &Enter, w, cx| {
                if !action.secondary && s.accept_mention(None, w, cx) {
                    cx.stop_propagation();
                }
            }))
            // Enter is bound to sending in the composer: with the menu open it picks instead.
            .capture_action(cx.listener(|s, _: &Submit, w, cx| {
                if s.accept_mention(None, w, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|s, _: &IndentInline, w, cx| {
                if s.accept_mention(None, w, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|s, _: &Escape, _, cx| {
                s.mention_dismissed = true;
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                deferred(div().absolute().bottom_full().left_0().ml_2().mb_2().w_full().max_w(px(520.)).child(menu)).with_priority(1),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{code_block, file_lines_mention, query_at, quote_mention, symbols};
    use std::path::Path;

    /// A comment survives the trip into a sent message and back: written out
    /// as the transcript keeps it, then read by the chip and by the marks.
    #[test]
    fn comments_survive_being_sent() {
        use super::super::{comments, composer::Draft, composer_view};
        use super::{comment_mention, quote_mention};
        let tricky = "Use `a < b` & \\escape\n“that” [here] > there — 100%\nok";
        let span = Some((((3, 1), 4), ((3, 2), 9)));
        let chip = comment_mention(quote_mention("the eyes <go> to the message & then"), "the eyes <go> to the message & then", tricky, span);
        let mut draft = Draft::chip(chip);
        draft.push_text(" and more");
        let shown = composer_view::replace_file_mentions(&draft, composer_view::Mentions::Chips);
        let (text, chips, comments) = chat_widgets::md::read_message(&shown);
        assert_eq!(chips, 1, "still one chip: {shown}");
        assert_eq!(comments.len(), 1);
        let comment = &comments[0];
        assert_eq!(comment.text, tricky.trim());
        assert_eq!(comment.about, "the eyes <go> to the message & then");
        assert_eq!(comment.span, span);
        assert!(text.ends_with(" and more"));
        let marks: Vec<_> = comments::sent_comments(&shown).collect();
        assert_eq!(marks, [comment.clone()], "the marks read it too");
        // What the agent gets: the quote, then the comment.
        let sent = composer_view::replace_file_mentions(&draft, composer_view::Mentions::Paths);
        assert!(sent.contains("> the eyes <go> to the message & then"));
        assert!(sent.contains(tricky.trim()));
    }

    #[test]
    fn fences_outlast_backticks_inside() {
        assert_eq!(code_block("rs", "let a = 1;\n"), "```rs\nlet a = 1;\n```");
        assert_eq!(code_block("md", "```\nx\n```"), "````md\n```\nx\n```\n````");
    }

    #[test]
    fn file_lines_send_a_reference_and_the_code() {
        let m = file_lines_mention(Path::new("/p/src/a.rs"), Some(Path::new("/p")), 3, 4, "x\ny");
        assert_eq!(m.label, "a.rs:3-4");
        assert_eq!(m.reference, "@src/a.rs:3-4");
        assert_eq!(m.sent, "\n\n@src/a.rs:3-4\n```rs\nx\ny\n```\n\n");
    }

    #[test]
    fn quotes_keep_their_lines() {
        let m = quote_mention("first line\n\nsecond");
        assert_eq!(m.label, "“first line…”");
        assert_eq!(m.sent, "\n\n> first line\n>\n> second\n\n");
    }

    #[test]
    fn finds_the_query_being_typed() {
        assert_eq!(query_at("look at @src/ma", 15), Some((8, "src/ma")));
        assert_eq!(query_at("@", 1), Some((0, "")));
        assert_eq!(query_at("mail me@host", 12), None);
        assert_eq!(query_at("@done and more", 14), None);
    }

    #[test]
    fn finds_declarations() {
        let found = symbols("pub struct Workspace {\n    pub fn new() {}\nexport default function App() {}\nclass Foo:\n");
        let names: Vec<_> = found.iter().map(|(n, k, l)| (n.as_str(), *k, *l)).collect();
        assert_eq!(names, [("Workspace", "struct", 1), ("new", "fn", 2), ("App", "function", 3), ("Foo", "class", 4)]);
    }
}
