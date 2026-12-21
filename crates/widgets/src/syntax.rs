//! Tree-sitter syntax highlighting (GPUI Component's grammars, as in Zed), in
//! Atom's One Light and One Dark. Carried over from Gitflow. Styles are split
//! per line so virtualized views can colour only what they draw, and both
//! themes are computed, so switching appearance is free.
use gpui::{HighlightStyle, SharedString};
use gpui_component::{
    Rope,
    highlighter::{HighlightTheme, LanguageConfig, LanguageRegistry, SyntaxHighlighter},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    rc::Rc,
    sync::LazyLock,
};

/// Larger files show as plain text; highlighting them would stall the view.
const MAX_BYTES: usize = 1_500_000;
const MAX_LINES: usize = 40_000;

pub type LineStyles = Vec<(Range<usize>, HighlightStyle)>;

/// How many lines are coloured at a time. Styling costs far more than its
/// share on long ranges, so a text is coloured block by block, as its lines
/// are asked for: a long file costs only what's drawn of it.
const BLOCK: usize = 64;

/// A text read by its grammar, not yet coloured. Made anywhere, including off
/// the UI thread; [`Highlights`] colours it.
pub struct Parsed {
    highlighter: SyntaxHighlighter,
    /// Where each line starts in the parsed text, and how long it is.
    starts: Vec<usize>,
    lens: Vec<usize>,
    len: usize,
}
const _: fn() = || {
    fn sendable<T: Send>() {}
    sendable::<Parsed>();
};

/// One theme's styles for a block of lines.
type Blocks = HashMap<(bool, usize), Rc<Vec<LineStyles>>>;

/// A text's syntax colours, by line and for either theme, worked out as lines
/// are asked for.
pub struct Highlights {
    parsed: Parsed,
    blocks: RefCell<Blocks>,
}
impl From<Parsed> for Highlights {
    fn from(parsed: Parsed) -> Self {
        Self { parsed, blocks: RefCell::default() }
    }
}
impl Highlights {
    /// How many lines the text has.
    pub fn len(&self) -> usize {
        self.parsed.starts.len()
    }
    pub fn is_empty(&self) -> bool {
        self.parsed.starts.is_empty()
    }
    pub fn line(&self, dark: bool, n: usize) -> Option<LineStyles> {
        if n >= self.len() {
            return None;
        }
        let block = n / BLOCK;
        let styles = self.blocks.borrow_mut().entry((dark, block)).or_insert_with(|| Rc::new(self.parsed.block(dark, block))).clone();
        styles.get(n % BLOCK).cloned()
    }
}
impl Parsed {
    fn block(&self, dark: bool, block: usize) -> Vec<LineStyles> {
        let (from, to) = (block * BLOCK, ((block + 1) * BLOCK).min(self.starts.len()));
        let bytes = self.starts[from]..self.starts.get(to).copied().unwrap_or(self.len);
        let theme: &HighlightTheme = if dark { &ONE_DARK } else { &ONE_LIGHT };
        per_line(&self.highlighter.styles(&bytes, theme), &self.starts[from..to], &self.lens[from..to])
    }
}

/// The grammar for a file name or a fenced code block's tag, if one is bundled.
pub fn language(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    match file {
        "makefile" | "gnumakefile" => return Some("make"),
        "cmakelists.txt" => return Some("cmake"),
        _ => {}
    }
    let ext = file.rsplit_once('.').map(|(_, e)| e).unwrap_or(file);
    let lang = match ext {
        "rs" | "rust" => "rust",
        "ts" | "mts" | "cts" | "typescript" => "typescript",
        // The bundled TSX grammar carries only TypeScript's own highlight query (no
        // strings, keywords or JSX); JavaScript's reads TSX far better.
        "tsx" => "javascript",
        "js" | "mjs" | "cjs" | "jsx" | "javascript" => "javascript",
        "py" | "pyi" | "python" => "python",
        "go" | "golang" => "go",
        "rb" | "ruby" | "rake" | "gemspec" => "ruby",
        "java" => "java",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "c++" => "cpp",
        "cs" | "csharp" => "csharp",
        "css" | "scss" => "css",
        // No grammars of their own here; HTML's reads their tags well enough.
        "html" | "htm" | "svg" | "xml" | "astro" => "html",
        "json" | "jsonc" | "json5" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "md" | "markdown" | "mdx" => "markdown",
        "sh" | "bash" | "zsh" | "shell" | "console" => "bash",
        "sql" => "sql",
        "swift" => "swift",
        "zig" => "zig",
        "ex" | "exs" | "elixir" => "elixir",
        "graphql" | "gql" => "graphql",
        "proto" | "protobuf" => "proto",
        "scala" | "sc" => "scala",
        "diff" | "patch" => "diff",
        "erb" => "erb",
        "ejs" => "ejs",
        "make" | "mk" => "make",
        "cmake" => "cmake",
        "tf" | "tfvars" | "hcl" | "terraform" | "nomad" => "hcl",
        "prisma" => "prisma",
        _ => return None,
    };
    register_extra_grammars();
    Some(lang)
}

/// Grammars GPUI Component doesn't bundle, with our own highlight queries
/// (written for its highlighter, where the first capture on a node wins).
const EXTRA_GRAMMARS: &[(&str, tree_sitter_language::LanguageFn, &str)] = &[
    ("hcl", tree_sitter_hcl::LANGUAGE, include_str!("syntax/hcl.scm")),
    ("prisma", tree_sitter_prisma_io::LANGUAGE, include_str!("syntax/prisma.scm")),
];

/// Add [`EXTRA_GRAMMARS`] to GPUI Component's registry, once, before any
/// highlighter or code editor looks a language up.
fn register_extra_grammars() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for &(name, language, highlights) in EXTRA_GRAMMARS {
            let config = LanguageConfig::new(name, tree_sitter::Language::new(language), vec![], highlights, "", "");
            LanguageRegistry::singleton().register(name, &config);
        }
    });
}

/// Read `lines` (already tab-expanded) as `lang`. This is the parse alone,
/// which is quick and may run on any thread.
pub fn parse<S: AsRef<str>>(lang: &str, lines: &[S]) -> Option<Parsed> {
    if lines.len() > MAX_LINES {
        return None;
    }
    let mut text = String::new();
    let (mut starts, mut lens) = (Vec::with_capacity(lines.len()), Vec::with_capacity(lines.len()));
    for l in lines {
        let l = l.as_ref();
        starts.push(text.len());
        lens.push(l.len());
        text.push_str(l);
        text.push('\n');
    }
    if text.len() > MAX_BYTES {
        return None;
    }
    register_extra_grammars();
    let mut highlighter = SyntaxHighlighter::new(lang);
    highlighter.update(None, &Rope::from_str(&text), None);
    Some(Parsed { highlighter, starts, lens, len: text.len() })
}

/// [`parse`] for a whole text, its tabs expanded to `tab` columns: what a
/// background task calls, where the UI thread's tab width can't be read.
pub fn parse_text(name: &str, text: &str, tab: usize) -> Option<Parsed> {
    let lines: Vec<String> = text.lines().map(|l| expand_tabs_to(l, tab)).collect();
    parse(language(name)?, &lines)
}

/// Highlight `lines` (already tab-expanded) as `lang`, for both themes.
pub fn highlight(lang: &str, lines: &[SharedString]) -> Option<Highlights> {
    parse(lang, lines).map(Highlights::from)
}

pub const DEFAULT_TAB_WIDTH: usize = 4;

thread_local! {
    /// How code is indented on screen: columns per tab stop, and whether indent
    /// guides are drawn. Kept here, like the fonts, because views read them deep
    /// inside list closures; everything that draws runs on the one UI thread.
    static INDENTATION: Cell<(usize, bool)> = const { Cell::new((DEFAULT_TAB_WIDTH, true)) };
}

/// Set the tab width (clamped to 1–8) and whether indent guides show.
pub fn set_indentation(tab_width: usize, guides: bool) {
    INDENTATION.set((tab_width.clamp(1, 8), guides));
}
pub fn tab_width() -> usize {
    INDENTATION.get().0
}
pub fn show_guides() -> bool {
    INDENTATION.get().1
}

/// A line with its tabs expanded to spaces, up to the next tab stop (a tab has
/// no width of its own in a text run).
pub fn expand_tabs(line: &str) -> String {
    expand_tabs_to(line, tab_width())
}

/// `expand_tabs` for a given tab width, for where the UI thread's can't be read.
pub fn expand_tabs_to(line: &str, width: usize) -> String {
    if !line.contains('\t') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + width * 2);
    let mut column = 0;
    for c in line.chars() {
        if c == '\t' {
            let pad = width - column % width;
            out.extend(std::iter::repeat_n(' ', pad));
            column += pad;
        } else {
            out.push(c);
            column += 1;
        }
    }
    out
}

/// The part of `line` that bytes `from..to` of its expanded form (as
/// `expand_tabs` draws it) show. A tab is taken when any of its spaces are.
pub fn source_span(line: &str, from: usize, to: usize) -> &str {
    source_span_to(line, from, to, tab_width())
}

fn source_span_to(line: &str, from: usize, to: usize, width: usize) -> &str {
    if !line.contains('\t') {
        return line.get(from.min(line.len())..to.min(line.len()).max(from.min(line.len()))).unwrap_or_default();
    }
    // Walk the line, tracking where each character starts and ends when expanded.
    let (mut start, mut end) = (line.len(), line.len());
    let (mut shown, mut column) = (0, 0);
    for (i, c) in line.char_indices() {
        let size = if c == '\t' { width - column % width } else { c.len_utf8() };
        column += if c == '\t' { size } else { 1 };
        let next = shown + size;
        if start == line.len() && next > from {
            start = i;
        }
        if next > to && end == line.len() {
            end = if shown < to && c == '\t' { i + 1 } else { i };
        }
        shown = next;
    }
    line.get(start..end.max(start)).unwrap_or_default()
}

/// A text as the lines views draw: no line endings, tabs expanded.
pub fn lines(text: &str) -> Vec<SharedString> {
    text.lines().map(|l| expand_tabs(l).into()).collect()
}

/// Where vertical indent guides fall in a run of lines (as `lines` makes them):
/// the indent step in columns, and how many guides each line carries. A guide
/// sits at every step left of a line's text; a blank line takes the lesser of
/// the lines around it, so guides run unbroken through gaps in a block.
pub fn indent_guides<S: AsRef<str>>(lines: &[S]) -> (usize, Vec<u16>) {
    let indents: Vec<Option<usize>> = lines
        .iter()
        .map(|l| {
            let l = l.as_ref();
            let text = l.trim_start_matches(' ');
            (!text.trim().is_empty()).then(|| l.len() - text.len())
        })
        .collect();
    // The step is the commonest rise from one non-blank line to the next.
    let mut rises = [0usize; 9];
    let mut last = 0;
    for &n in indents.iter().flatten() {
        if n > last && n - last <= 8 && n - last >= 2 {
            rises[n - last] += 1;
        }
        last = n;
    }
    let unit = (2..=8).max_by_key(|&s| (rises[s], s == 4)).filter(|&s| rises[s] > 0).unwrap_or(4);
    let levels = |n: usize| n.div_ceil(unit) as u16;
    let mut out = vec![0; lines.len()];
    let mut below = 0;
    for (i, indent) in indents.iter().enumerate().rev() {
        if let Some(n) = indent {
            below = levels(*n);
        }
        out[i] = below;
    }
    let mut above = 0;
    for (i, indent) in indents.iter().enumerate() {
        match indent {
            Some(_) => above = out[i],
            None => out[i] = out[i].min(above),
        }
    }
    (unit, out)
}

/// How many highlighted texts each generation of the cache holds.
const CACHE: usize = 256;

type Seen = HashMap<u64, Option<Rc<Highlights>>>;
/// Per streaming code block: its line count when last highlighted, and the result.
type Streaming = HashMap<String, (usize, Option<Rc<Highlights>>)>;

thread_local! {
    /// Highlighted texts in two generations: when the newer fills it becomes
    /// the older, so what was drawn recently survives instead of the whole
    /// cache being dropped at once.
    static SEEN: RefCell<(Seen, Seen)> = RefCell::default();
    static STREAMING: RefCell<Streaming> = RefCell::default();
}

fn key(lang: &str, text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    // Ranges index the tab-expanded lines, so the width is part of the key.
    (lang, tab_width(), text).hash(&mut hasher);
    hasher.finish()
}

fn remembered(key: u64) -> Option<Option<Rc<Highlights>>> {
    SEEN.with_borrow_mut(|(new, old)| {
        if let Some(hit) = new.get(&key) {
            return Some(hit.clone());
        }
        let hit = old.remove(&key)?;
        remember(new, old, key, hit.clone());
        Some(hit)
    })
}

fn remember(new: &mut Seen, old: &mut Seen, key: u64, made: Option<Rc<Highlights>>) {
    if new.len() >= CACHE {
        *old = std::mem::take(new);
    }
    new.insert(key, made);
}

/// Highlight a whole text by its `lines`, remembering the result. Views are
/// rebuilt on every frame, and a code block or a diff side must not be parsed
/// again each time. `None` when no grammar fits or the text is too large.
pub fn cached(name: &str, text: &str) -> Option<Rc<Highlights>> {
    let lang = language(name)?;
    let key = key(lang, text);
    if let Some(hit) = remembered(key) {
        return hit;
    }
    let made = highlight(lang, &lines(text)).map(Rc::new);
    SEEN.with_borrow_mut(|(new, old)| remember(new, old, key, made.clone()));
    made
}

/// Highlight a code block that is still streaming in, known by `place`. Each
/// chunk changes its text, and parsing it all again per chunk made long blocks
/// stutter, so it is only highlighted again once it gains a line: the
/// colours already worked out still fit the lines before, and the line being
/// written shows plain until it's done. Once the fence closes the block is
/// drawn through [`cached`] again, in full colour.
pub fn streaming(place: &str, name: &str, text: &str) -> Option<Rc<Highlights>> {
    let lang = language(name)?;
    if let Some(hit) = remembered(key(lang, text)) {
        return hit;
    }
    let count = text.lines().count();
    if let Some(hit) = STREAMING.with_borrow(|s| s.get(place).filter(|(n, _)| *n == count).map(|(_, h)| h.clone())) {
        return hit;
    }
    // Only finished lines: the one being written may be cut mid-token.
    let done = text.rfind('\n').map_or("", |n| &text[..n]);
    let made = highlight(lang, &lines(done)).map(Rc::new);
    STREAMING.with_borrow_mut(|s| {
        // Blocks that finished streaming leave entries behind.
        if s.len() >= 64 {
            s.clear();
        }
        s.insert(place.to_string(), (count, made.clone()));
    });
    made
}

/// The code colours, for gpui-component's own code editor.
pub fn editor_theme(dark: bool) -> std::sync::Arc<HighlightTheme> {
    std::sync::Arc::new(if dark { ONE_DARK.clone() } else { ONE_LIGHT.clone() })
}

/// Code colours: Atom's One Dark and One Light, in plain weights.
static ONE_DARK: LazyLock<HighlightTheme> = LazyLock::new(|| {
    one(
        "dark",
        Ui {
            fg: "#abb2bf",
            comment: "#5c6370",
            red: "#e06c75",
            orange: "#d19a66",
            yellow: "#e5c07b",
            green: "#98c379",
            cyan: "#56b6c2",
            blue: "#61afef",
            purple: "#c678dd",
        },
    )
});
static ONE_LIGHT: LazyLock<HighlightTheme> = LazyLock::new(|| {
    one(
        "light",
        Ui {
            fg: "#383a42",
            comment: "#a0a1a7",
            red: "#e45649",
            orange: "#986801",
            yellow: "#c18401",
            green: "#50a14f",
            cyan: "#0184bc",
            blue: "#4078f2",
            purple: "#a626a4",
        },
    )
});

struct Ui {
    fg: &'static str,
    comment: &'static str,
    red: &'static str,
    orange: &'static str,
    yellow: &'static str,
    green: &'static str,
    cyan: &'static str,
    blue: &'static str,
    purple: &'static str,
}
fn one(appearance: &str, c: Ui) -> HighlightTheme {
    let color = |hex: &str| serde_json::json!({ "color": hex });
    let syntax = serde_json::json!({
        "attribute": color(c.orange),
        "boolean": color(c.orange),
        "comment": color(c.comment),
        "comment.doc": color(c.comment),
        "constant": color(c.orange),
        "constructor": color(c.yellow),
        "embedded": color(c.fg),
        "enum": color(c.yellow),
        "function": color(c.blue),
        "keyword": color(c.purple),
        "label": color(c.blue),
        "link_text": color(c.blue),
        "link_uri": color(c.cyan),
        "number": color(c.orange),
        "operator": color(c.cyan),
        "preproc": color(c.purple),
        "property": color(c.red),
        "punctuation": color(c.fg),
        "punctuation.bracket": color(c.fg),
        "punctuation.delimiter": color(c.fg),
        "punctuation.list_marker": color(c.red),
        "punctuation.special": color(c.purple),
        "string": color(c.green),
        "string.escape": color(c.cyan),
        "string.regex": color(c.cyan),
        "string.special": color(c.cyan),
        "string.special.symbol": color(c.cyan),
        "tag": color(c.red),
        "tag.doctype": color(c.purple),
        "text.literal": color(c.green),
        "title": color(c.red),
        "type": color(c.yellow),
        "variable": color(c.fg),
        "variable.special": color(c.red),
        "variant": color(c.blue),
    });
    serde_json::from_value(serde_json::json!({
        "name": format!("One {appearance}"),
        "appearance": appearance,
        "style": {
            "editor.foreground": c.fg,
            // The cursor's line: a faint wash, so it reads on any editor background.
            "editor.active_line.background": if appearance == "dark" { "#ffffff0a" } else { "#0000000a" },
            "syntax": syntax,
        },
    }))
    .expect("One theme")
}

/// Clip whole-text styles to each line, as line-relative ranges.
/// Styles over byte ranges of a text, split among the lines that start at
/// `starts` and are `lens` long.
fn per_line(styles: &[(Range<usize>, HighlightStyle)], starts: &[usize], lens: &[usize]) -> Vec<LineStyles> {
    let mut out = vec![LineStyles::new(); starts.len()];
    for (range, style) in styles {
        if *style == HighlightStyle::default() || range.is_empty() {
            continue;
        }
        let mut line = starts.partition_point(|s| *s <= range.start).saturating_sub(1);
        while line < starts.len() {
            let (start, len) = (starts[line], lens[line]);
            if start >= range.end {
                break;
            }
            let from = range.start.max(start) - start;
            let to = range.end.min(start + len) - start;
            if from < to {
                out[line].push((from..to, *style));
            }
            line += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{cached, expand_tabs_to, highlight, indent_guides, language, lines};
    use gpui::SharedString;
    #[test]
    fn picks_languages_by_name() {
        assert_eq!(language("src/main.rs"), Some("rust"));
        assert_eq!(language("App.TSX"), Some("javascript"));
        assert_eq!(language("Makefile"), Some("make"));
        assert_eq!(language("py"), Some("python"));
        assert_eq!(language("notes.txt"), None);
        assert_eq!(language("infra/main.tf"), Some("hcl"));
        assert_eq!(language("prod.tfvars"), Some("hcl"));
        assert_eq!(language("prisma/schema.prisma"), Some("prisma"));
    }
    #[test]
    fn editor_marks_the_cursor_line() {
        for dark in [false, true] {
            let line = super::editor_theme(dark).style.editor_active_line.expect("an active-line colour");
            assert!(line.a > 0. && line.a < 0.1, "a faint wash, not a solid fill");
        }
    }
    #[test]
    fn query_predicates_see_the_node_text() {
        // Rust's query colours `Vec` in `Vec::new()` as a type only through
        // `#match? "^[A-Z]"`, which needs the node's own text.
        let lines = ["fn main() { let v = Vec::new(); }"].map(SharedString::from);
        let h = highlight("rust", &lines).expect("rust grammar");
        let at = lines[0].find("Vec").unwrap();
        let ty = super::editor_theme(true).style.syntax.style("type").and_then(|s| s.color);
        let vec = h.line(true, 0).unwrap().into_iter().find(|(r, _)| r.start == at).and_then(|(_, s)| s.color);
        assert!(ty.is_some() && vec == ty, "`Vec` is coloured as a type");
    }
    #[test]
    fn colours_prisma() {
        let lines = [
            "datasource db {",
            "  url   = env(\"DATABASE_URL\")",
            "}",
            "model User {",
            "  id    Int    @id @default(autoincrement())",
            "  email String @unique @db.VarChar(255) // login",
            "  role  Role?  @default(USER)",
            "  @@map(\"users\")",
            "}",
        ]
        .map(SharedString::from);
        let h = highlight(language("schema.prisma").unwrap(), &lines).expect("prisma grammar");
        let colour = |n: usize, word: &str| {
            let at = lines[n].find(word).unwrap();
            h.line(true, n).unwrap().iter().find(|(r, _)| r.start <= at && at + word.len() <= r.end).and_then(|(_, s)| s.color)
        };
        for (n, word) in [
            (0, "datasource"), (1, "url"), (1, "env"), (1, "\"DATABASE_URL\""), (3, "model"), (3, "User"),
            (4, "Int"), (4, "@id"), (4, "default"), (4, "autoincrement"), (5, "db.VarChar"), (5, "255"),
            (5, "// login"), (6, "USER"), (7, "@@"), (7, "map"), (7, "\"users\""),
        ] {
            let at = lines[n].find(word).unwrap();
            let styles = h.line(true, n).unwrap();
            let every = (at..at + word.len()).all(|i| styles.iter().any(|(r, s)| r.contains(&i) && s.color.is_some()));
            assert!(every, "{word:?} on line {n} has a colour");
        }
        // Arguments keep their own colours rather than one for the whole call.
        assert_ne!(colour(4, "default"), colour(4, "autoincrement"));
        assert_ne!(colour(4, "id "), colour(4, "Int"), "field name and type differ");
    }
    #[test]
    fn colours_terraform() {
        let lines = [
            "resource \"aws_instance\" \"web\" {",
            "  ami   = var.ami # pinned",
            "  tags  = { Name = \"web-${local.env}\" }",
            "  count = length(var.zones)",
            "}",
        ]
        .map(SharedString::from);
        let h = highlight(language("main.tf").unwrap(), &lines).expect("hcl grammar");
        let coloured = |n: usize, word: &str| {
            let at = lines[n].find(word).unwrap();
            // Coloured, and not just the editor's plain text colour.
            let plain = super::editor_theme(true).style.editor_foreground;
            h.line(true, n).unwrap().iter().any(|(r, s)| r.start <= at && at + word.len() <= r.end && s.color.is_some() && s.color != plain)
        };
        for (n, word) in [(0, "resource"), (0, "aws_instance"), (1, "ami"), (1, "var"), (1, "# pinned"), (2, "local"), (3, "length")] {
            assert!(coloured(n, word), "{word:?} on line {n} has a colour");
        }
    }
    #[test]
    fn styles_stay_within_their_lines() {
        let lines = ["fn main() {", "    let x = \"hi\";", "}"].map(SharedString::from);
        let h = highlight("rust", &lines).expect("rust grammar");
        assert_eq!(h.len(), 3);
        assert!(h.line(true, 0).unwrap().iter().any(|(r, _)| &lines[0][r.clone()] == "fn"));
        for n in 0..3 {
            assert!(h.line(false, n).unwrap().iter().all(|(r, _)| r.end <= lines[n].len()));
        }
        assert!(h.line(true, 3).is_none());
    }
    #[test]
    fn lines_colour_the_same_block_by_block() {
        // Past one block, with a comment running across the join.
        let mut src: Vec<String> = (0..super::BLOCK - 1).map(|n| format!("let x{n} = \"s\";")).collect();
        src.extend(["/* a comment".to_string(), "still the comment */ fn f() {}".to_string(), "struct S;".to_string()]);
        let h = highlight("rust", &src.iter().map(SharedString::from).collect::<Vec<_>>()).expect("rust grammar");
        let last = super::BLOCK;
        let comment = h.line(true, last).unwrap();
        assert!(comment.iter().any(|(r, _)| r.start == 0), "a comment begun in the block before still colours this one");
        assert_eq!(h.line(true, 0), h.line(true, 1));
        assert!(h.line(true, last + 1).unwrap().iter().any(|(r, _)| &src[last + 1][r.clone()] == "struct"));
    }
    #[test]
    fn caches_by_language_and_text() {
        let text = "fn main() {\n\tlet x = 1;\n}\n";
        let first = cached("rust", text).expect("rust grammar");
        assert!(std::rc::Rc::ptr_eq(&first, &cached("a/b.rs", text).unwrap()));
        assert_eq!(first.len(), lines(text).len());
        assert_eq!(lines(text)[1], "    let x = 1;");
        assert!(cached("txt", text).is_none());
    }

    #[test]
    fn indent_guides_follow_the_step_and_bridge_blank_lines() {
        let src = ["fn a() {", "  if x {", "    y();", "", "    z();", "  }", "", "}"];
        let (unit, levels) = indent_guides(&src);
        assert_eq!(unit, 2);
        assert_eq!(levels, [0, 1, 2, 2, 2, 1, 0, 0]);
        assert_eq!(indent_guides(&["a", "    b"]).0, 4);
        assert_eq!(indent_guides::<&str>(&[]).1, Vec::<u16>::new());
    }

    #[test]
    fn tabs_expand_to_the_next_stop() {
        assert_eq!(expand_tabs_to("\tx", 4), "    x");
        assert_eq!(expand_tabs_to("ab\tc", 4), "ab  c");
        assert_eq!(expand_tabs_to("\t\tx", 2), "    x");
        assert_eq!(expand_tabs_to("abcd\te", 4), "abcd    e");
        assert_eq!(expand_tabs_to("no tabs", 8), "no tabs");
        assert_eq!(super::source_span_to("\tlet x", 0, 9, 4), "\tlet x");
        assert_eq!(super::source_span_to("\tlet x", 4, 7, 4), "let");
        assert_eq!(super::source_span_to("a\tb", 0, 2, 4), "a\t");
        assert_eq!(super::source_span_to("café", 0, 5, 4), "café");
    }
}
