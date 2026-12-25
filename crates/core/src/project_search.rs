//! Searching every folder of a project for text (⌘ ⇧ F), as Zed's project
//! search does: a literal or a regex, matching case or not, whole words or
//! not, narrowed by globs to include and exclude. Ignored files are skipped,
//! as Git sees them. Files are read in parallel and each one with a match is
//! handed back as it's found, with its matched lines and a little context.
use regex::{Regex, RegexBuilder};
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// Lines shown above and below each matched line.
pub const CONTEXT: usize = 1;
/// Matches past which the search stops: more says the query wants narrowing.
pub const MAX_MATCHES: usize = 10_000;
/// Larger files are skipped: generated, or data rather than code.
const MAX_FILE: u64 = 4 * 1024 * 1024;
/// A line longer than this shows only around its first match.
const MAX_LINE: usize = 300;
/// How much of a long line shows before its first match.
const LEAD: usize = 60;

/// What to search for, and where.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub text: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Globs, comma-separated, a file's path must match one of (when any are given).
    pub include: String,
    /// Globs, comma-separated, a file's path must match none of.
    pub exclude: String,
}

impl Query {
    /// The pattern the query stands for, or why it's not a valid one.
    pub fn matcher(&self) -> Result<Regex, String> {
        let pattern = if self.regex { self.text.clone() } else { regex::escape(&self.text) };
        let pattern = if self.whole_word { format!(r"\b(?:{pattern})\b") } else { pattern };
        RegexBuilder::new(&pattern)
            .case_insensitive(!self.case_sensitive)
            .multi_line(true)
            .build()
            .map_err(|e| match e {
                regex::Error::Syntax(s) => s.lines().last().unwrap_or("Invalid regex").trim_start_matches("error: ").to_string(),
                e => e.to_string(),
            })
    }
}

/// A line shown in the results: a match's, or one around it for context.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// 0-based.
    pub number: usize,
    /// As shown: cut down around the first match when the line is long.
    pub text: String,
    /// Where the matches fall in `text`, as byte ranges. Empty for context.
    pub matches: Vec<Range<usize>>,
    /// Where the first match is in the file's line, as bytes, to select it
    /// there. `None` for context.
    pub first: Option<Range<usize>>,
}

/// One file's matches.
#[derive(Clone, Debug)]
pub struct FileMatches {
    /// Which of the searched roots it's under, and its path.
    pub root: usize,
    pub path: PathBuf,
    /// Matched lines with their context, in order; a gap in the numbers is a
    /// break between excerpts.
    pub lines: Vec<Line>,
    /// How many matches, which may be more than the lines show.
    pub count: usize,
}

/// How a search ended.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    pub files: usize,
    pub matches: usize,
    /// It stopped at [`MAX_MATCHES`].
    pub limited: bool,
}

/// Search `roots` for `query`, calling `found` from the walking threads with
/// each file that matches. Stops early once `cancel` is set.
pub fn search(roots: &[PathBuf], query: &Query, cancel: &Arc<AtomicBool>, found: impl Fn(FileMatches) + Send + Sync) -> Result<Summary, String> {
    let matcher = query.matcher()?;
    if query.text.is_empty() {
        return Ok(Summary::default());
    }
    let matches = AtomicUsize::new(0);
    let files = AtomicUsize::new(0);
    let limited = AtomicBool::new(false);
    for (root_index, root) in roots.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) || limited.load(Ordering::Relaxed) {
            break;
        }
        let overrides = overrides(root, query)?;
        let walk = ignore::WalkBuilder::new(root)
            .hidden(false)
            .parents(true)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            // Ignore files count even outside a Git repository.
            .require_git(false)
            .overrides(overrides)
            .filter_entry(|e| e.file_name() != ".git")
            .build_parallel();
        let (matcher, found, matches, files, limited) = (&matcher, &found, &matches, &files, &limited);
        walk.run(|| {
            Box::new(move |entry| {
                use ignore::WalkState;
                if cancel.load(Ordering::Relaxed) || limited.load(Ordering::Relaxed) {
                    return WalkState::Quit;
                }
                let Ok(entry) = entry else { return WalkState::Continue };
                if !entry.file_type().is_some_and(|t| t.is_file()) || entry.metadata().is_ok_and(|m| m.len() > MAX_FILE) {
                    return WalkState::Continue;
                }
                if let Some(file) = search_file(root_index, entry.path(), matcher) {
                    let before = matches.fetch_add(file.count, Ordering::Relaxed);
                    if before >= MAX_MATCHES {
                        limited.store(true, Ordering::Relaxed);
                        return WalkState::Quit;
                    }
                    files.fetch_add(1, Ordering::Relaxed);
                    found(file);
                }
                WalkState::Continue
            })
        });
    }
    let limited = limited.load(Ordering::Relaxed);
    let matches = matches.load(Ordering::Relaxed);
    Ok(Summary { files: files.load(Ordering::Relaxed), matches: if limited { matches.min(MAX_MATCHES) } else { matches }, limited })
}

/// The include and exclude globs as the walker takes them, relative to `root`.
fn overrides(root: &Path, query: &Query) -> Result<ignore::overrides::Override, String> {
    let mut builder = ignore::overrides::OverrideBuilder::new(root);
    for glob in globs(&query.include) {
        builder.add(glob).map_err(|e| e.to_string())?;
    }
    for glob in globs(&query.exclude) {
        builder.add(&format!("!{glob}")).map_err(|e| e.to_string())?;
    }
    builder.build().map_err(|e| e.to_string())
}

fn globs(list: &str) -> impl Iterator<Item = &str> {
    list.split(',').map(str::trim).filter(|g| !g.is_empty())
}

/// `path`'s matches, unless it has none or isn't text.
pub fn search_file(root: usize, path: &Path, matcher: &Regex) -> Option<FileMatches> {
    let bytes = std::fs::read(path).ok()?;
    // A NUL early on means it's not text.
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    if !matcher.is_match(&text) {
        return None;
    }
    let (lines, count) = excerpts(&text, matcher);
    (count > 0).then(|| FileMatches { root, path: path.to_path_buf(), lines, count })
}

/// The lines of `text` with matches, and those around them, cut to show.
pub fn excerpts(text: &str, matcher: &Regex) -> (Vec<Line>, usize) {
    let all: Vec<&str> = text.lines().collect();
    let mut hits: Vec<(usize, Vec<Range<usize>>)> = Vec::new();
    let mut count = 0;
    for (n, line) in all.iter().enumerate() {
        let found: Vec<Range<usize>> = matcher.find_iter(line).filter(|m| !m.is_empty()).map(|m| m.range()).collect();
        if !found.is_empty() {
            count += found.len();
            hits.push((n, found));
        }
    }
    let mut out: Vec<Line> = Vec::new();
    for (i, (n, ranges)) in hits.iter().enumerate() {
        let from = n.saturating_sub(CONTEXT);
        // Context above, unless already shown (or a match itself).
        let shown_to = out.last().map(|l| l.number + 1).unwrap_or(0);
        for c in from.max(shown_to)..*n {
            out.push(context(c, all[c]));
        }
        let first = ranges[0].clone();
        let (text, matches) = cut(all[*n], ranges);
        out.push(Line { number: *n, text, matches, first: Some(first) });
        // Context below, up to the next match.
        let next = hits.get(i + 1).map_or(all.len(), |(m, _)| *m);
        for c in n + 1..(n + 1 + CONTEXT).min(next).min(all.len()) {
            out.push(context(c, all[c]));
        }
    }
    (out, count)
}

fn context(number: usize, line: &str) -> Line {
    let (text, _) = cut(line, &[]);
    Line { number, text, matches: Vec::new(), first: None }
}

/// A long line cut down to around its first match, the matches moved to fit;
/// those past the cut are dropped.
fn cut(line: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.len() <= MAX_LINE {
        return (line.to_string(), ranges.to_vec());
    }
    let first = ranges.first().map_or(0, |r| r.start);
    let start = floor(line, first.saturating_sub(LEAD));
    let end = floor(line, (start + MAX_LINE).min(line.len()));
    let lead = if start > 0 { "…" } else { "" };
    let tail = if end < line.len() { "…" } else { "" };
    let shift = |at: usize| at - start + lead.len();
    let kept = ranges
        .iter()
        .filter(|r| r.start >= start && r.start < end)
        .map(|r| shift(r.start)..shift(r.end.min(end)))
        .collect();
    (format!("{lead}{}{tail}", &line[start..end]), kept)
}

fn floor(s: &str, mut at: usize) -> usize {
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Replace every match of `matcher` in `text` with `with` (with `$1` and the
/// like filled in when `expand`), line by line as the search matched.
/// Returns the new text and how many were replaced.
pub fn replace_in_text(text: &str, matcher: &Regex, with: &str, expand: bool) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut count = 0;
    for piece in text.split_inclusive('\n') {
        let (body, ending) = match piece.strip_suffix("\r\n") {
            Some(body) => (body, "\r\n"),
            None => match piece.strip_suffix('\n') {
                Some(body) => (body, "\n"),
                None => (piece, ""),
            },
        };
        let n = matcher.find_iter(body).filter(|m| !m.is_empty()).count();
        if n == 0 {
            out.push_str(piece);
            continue;
        }
        count += n;
        let replaced = if expand { matcher.replace_all(body, with) } else { matcher.replace_all(body, regex::NoExpand(with)) };
        out.push_str(&replaced);
        out.push_str(ending);
    }
    (out, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(text: &str) -> Query {
        Query { text: text.into(), ..Default::default() }
    }

    #[test]
    fn literal_case_and_words() {
        let q = query("foo.bar");
        assert!(q.matcher().unwrap().is_match("x FOO.BAR y"));
        assert!(!q.matcher().unwrap().is_match("fooXbar"));
        let q = Query { case_sensitive: true, ..query("Foo") };
        assert!(!q.matcher().unwrap().is_match("foo"));
        let q = Query { whole_word: true, ..query("foo") };
        assert!(q.matcher().unwrap().is_match("a foo b"));
        assert!(!q.matcher().unwrap().is_match("food"));
        let q = Query { regex: true, ..query("fo+(") };
        assert!(q.matcher().is_err());
    }

    #[test]
    fn excerpts_merge_context() {
        let text = "a\nhit 1\nb\nc\nd\nhit 2\nhit 3\ne\n";
        let (lines, count) = excerpts(text, &query("hit").matcher().unwrap());
        assert_eq!(count, 3);
        let numbers: Vec<usize> = lines.iter().map(|l| l.number).collect();
        assert_eq!(numbers, vec![0, 1, 2, 4, 5, 6, 7]);
        assert_eq!(lines[1].matches, vec![0..3]);
        assert!(lines[2].matches.is_empty());
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("{}needle{}", "x".repeat(1000), "y".repeat(1000));
        let (lines, _) = excerpts(&line, &query("needle").matcher().unwrap());
        let l = &lines[0];
        assert!(l.text.len() < 400);
        assert_eq!(&l.text[l.matches[0].clone()], "needle");
        assert_eq!(l.first, Some(1000..1006));
    }

    #[test]
    fn replaces_keeping_line_endings() {
        let m = query("a").matcher().unwrap();
        assert_eq!(replace_in_text("a b\r\nA\nc", &m, "$x", false), ("$x b\r\n$x\nc".to_string(), 2));
        let m = Query { regex: true, ..query(r"(\w+)@") }.matcher().unwrap();
        assert_eq!(replace_in_text("me@x", &m, "<$1>", true).0, "<me>x");
    }

    #[test]
    fn searches_folders_respecting_ignores_and_globs() {
        let dir = std::env::temp_dir().join(format!("chat-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join(".gitignore"), "target\n").unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn needle() {}\n").unwrap();
        std::fs::write(dir.join("notes.md"), "needle\nneedle\n").unwrap();
        std::fs::write(dir.join("target/out.rs"), "needle\n").unwrap();
        std::fs::write(dir.join("bin"), b"needle\0").unwrap();
        let run = |q: Query| {
            let found = std::sync::Mutex::new(Vec::new());
            let summary = search(&[dir.clone()], &q, &Arc::new(AtomicBool::new(false)), |f| found.lock().unwrap().push(f)).unwrap();
            let mut paths: Vec<String> = found.into_inner().unwrap().iter().map(|f| f.path.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
            paths.sort();
            (summary, paths)
        };
        let (summary, paths) = run(query("needle"));
        assert_eq!(paths, vec!["notes.md", "src/a.rs"]);
        assert_eq!((summary.files, summary.matches), (2, 3));
        let (_, paths) = run(Query { include: "*.rs".into(), ..query("needle") });
        assert_eq!(paths, vec!["src/a.rs"]);
        let (_, paths) = run(Query { exclude: "src/**".into(), ..query("needle") });
        assert_eq!(paths, vec!["notes.md"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
