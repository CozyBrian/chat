//! Text model for dictation: the composer text around the insertion point
//! plus the dictated words, with spacing applied.

use super::VoiceEvent;
use std::ops::Range;

const PUNCT: &str = ".,;:!?)";

pub struct DictationView<'a> {
    pub before: &'a str,
    pub settled: &'a str,
    pub volatile: &'a str,
    pub after: &'a str,
}

pub struct Dictation {
    before: String,
    after: String,
    range: Range<usize>,
    /// Settled words with the leading space (if any) already applied.
    settled: String,
    /// The unsettled tail with its joining space already applied.
    volatile: String,
    /// `after`, with a leading space when the dictated words need one.
    after_view: String,
    /// Project filenames, symbols, and dev vocabulary for phonetic correction.
    custom_words: Vec<String>,
}

const DEFAULT_DEV_WORDS: &[&str] = &[
    "GPUI",
    "SQLite",
    "TypeScript",
    "JavaScript",
    "Tailwind",
    "Wrangler",
    "Cloudflare",
    "pnpm",
    "rustc",
    "rustfmt",
    "clippy",
    "cargo",
    "GitHub",
    "Parakeet",
    "Whisper",
    "Tauri",
    "React",
    "Next.js",
    "Vite",
    "Supabase",
    "Postgres",
    "GraphQL",
    "JSON",
    "YAML",
    "TOML",
    "MCP",
];

const SPOKEN_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "json", "toml", "yaml", "yml", "md", "css", "html", "py", "go",
    "swift", "sh", "sql", "env", "txt",
];

/// Strip standalone spoken hesitation fillers ("um", "uh", "umm", "uhh", "erm")
/// while preserving surrounding spacing, sentence-ending punctuation, and leading case.
fn clean_fillers(text: &str) -> String {
    let leading_ws = text.starts_with(char::is_whitespace);
    let trailing_ws = text.ends_with(char::is_whitespace);
    let mut kept: Vec<String> = Vec::new();
    let mut capitalize_next = false;
    for token in text.split_whitespace() {
        let stripped = token.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '?' | '!'));
        let lower = stripped.to_ascii_lowercase();
        let is_filler = matches!(lower.as_str(), "um" | "uh" | "umm" | "uhh" | "erm");
        if is_filler {
            if kept.is_empty() && token.chars().next().is_some_and(char::is_uppercase) {
                capitalize_next = true;
            }
            if let Some(punct) = token
                .chars()
                .last()
                .filter(|c| matches!(c, '.' | '?' | '!'))
                && let Some(last) = kept.last_mut()
                && !last.ends_with(['.', '?', '!'])
            {
                last.push(punct);
            }
            continue;
        }
        let mut word = token.to_string();
        if capitalize_next {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                word = format!("{}{}", first.to_uppercase(), chars.as_str());
            }
            capitalize_next = false;
        }
        kept.push(word);
    }
    if kept.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    if leading_ws {
        out.push(' ');
    }
    out.push_str(&kept.join(" "));
    if trailing_ws {
        out.push(' ');
    }
    out
}

/// Join spoken code file extensions like `"sidebar dot rs"` → `"sidebar.rs"`.
fn normalize_spoken_code_paths(text: &str) -> String {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < 3 {
        return text.to_string();
    }
    let leading_ws = text.starts_with(char::is_whitespace);
    let trailing_ws = text.ends_with(char::is_whitespace);
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if i + 2 < tokens.len() && tokens[i + 1].eq_ignore_ascii_case("dot") {
            let ext_raw = tokens[i + 2];
            let ext_clean = ext_raw.trim_end_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '?' | '!'));
            let ext_lower = ext_clean.to_ascii_lowercase();
            let stem_clean = tokens[i].trim_matches(|c: char| matches!(c, ',' | ';'));
            if !stem_clean.is_empty()
                && stem_clean
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.'))
                && SPOKEN_EXTENSIONS.contains(&ext_lower.as_str())
            {
                let suffix = &ext_raw[ext_clean.len()..];
                out.push(format!("{stem_clean}.{ext_lower}{suffix}"));
                i += 3;
                continue;
            }
        }
        out.push(tokens[i].to_string());
        i += 1;
    }
    let mut joined = String::new();
    if leading_ws {
        joined.push(' ');
    }
    joined.push_str(&out.join(" "));
    if trailing_ws {
        joined.push(' ');
    }
    joined
}

fn match_key(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Standard American Soundex for English/ASCII phonetic matching (adapted from Handy).
fn soundex_code(s: &str) -> [u8; 4] {
    let mut bytes = s.bytes().filter(u8::is_ascii_alphabetic);
    let Some(first) = bytes.next() else {
        return *b"0000";
    };
    let map = |b: u8| -> u8 {
        match b.to_ascii_uppercase() {
            b'B' | b'F' | b'P' | b'V' => b'1',
            b'C' | b'G' | b'J' | b'K' | b'Q' | b'S' | b'X' | b'Z' => b'2',
            b'D' | b'T' => b'3',
            b'L' => b'4',
            b'M' | b'N' => b'5',
            b'R' => b'6',
            _ => 0,
        }
    };
    let mut out = [b'0'; 4];
    out[0] = first.to_ascii_uppercase();
    let mut prev = map(first);
    let mut idx = 1;
    for b in bytes {
        let code = map(b);
        if code != 0 && code != prev {
            out[idx] = code;
            idx += 1;
            if idx == 4 {
                break;
            }
        }
        if !matches!(b.to_ascii_uppercase(), b'H' | b'W') {
            prev = code;
        }
    }
    out
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0; b_chars.len() + 1];
    for (i, &ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}

const NGRAM_BOUNDARY_STOPWORDS: &[&str] = &[
    "the", "a", "an", "and", "or", "in", "on", "at", "to", "for", "of", "with", "by", "from",
    "into", "is", "are", "was", "be", "this", "that", "it", "check", "fix", "run", "open",
];

fn is_boundary_stopword(word: &str) -> bool {
    let clean = match_key(word);
    NGRAM_BOUNDARY_STOPWORDS.contains(&clean.as_str())
}

/// Apply Handy-style phonetic + Levenshtein n-gram matching against project
/// filenames, symbols, and dev vocabulary.
fn apply_custom_words(text: &str, custom_words: &[String]) -> String {
    if text.trim().is_empty() || custom_words.is_empty() {
        return text.to_string();
    }
    let keys: Vec<(usize, String)> = custom_words
        .iter()
        .enumerate()
        .filter_map(|(i, w)| {
            let k = match_key(w);
            (k.len() >= 4 && k.len() <= 48 && k.chars().all(|c| c.is_ascii_alphanumeric()))
                .then_some((i, k))
        })
        .collect();
    if keys.is_empty() {
        return text.to_string();
    }

    let leading_ws = text.starts_with(char::is_whitespace);
    let trailing_ws = text.ends_with(char::is_whitespace);
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut result: Vec<String> = Vec::with_capacity(words.len());
    let mut i = 0;

    while i < words.len() {
        let mut best_window: Option<(usize, &str, &str, &str, usize, f64)> = None;
        for n in 1..=3 {
            if i + n > words.len() {
                continue;
            }
            let slice = &words[i..i + n];
            let has_stopword_edge =
                n > 1 && (is_boundary_stopword(slice[0]) || is_boundary_stopword(slice[n - 1]));
            let candidate: String = slice.iter().map(|w| match_key(w)).collect();
            if candidate.len() < 4
                || candidate.len() > 48
                || !candidate.chars().all(|c| c.is_ascii_alphanumeric())
            {
                continue;
            }
            let first = slice[0];
            let last = slice[n - 1];
            let lead_punct = &first[..first.find(char::is_alphanumeric).unwrap_or(0)];
            let trail_idx = last
                .rfind(char::is_alphanumeric)
                .map(|p| p + last[p..].chars().next().map_or(0, char::len_utf8))
                .unwrap_or(last.len());
            let trail_punct = &last[trail_idx..];

            let threshold = if n == 1 { 0.22 } else { 0.18 };
            for (word_idx, key) in &keys {
                let target = &custom_words[*word_idx];
                let cand_len = candidate.len();
                let key_len = key.len();
                let max_len = cand_len.max(key_len) as f64;
                let max_allowed_diff = (max_len * 0.25).floor().max(1.0);
                if cand_len.abs_diff(key_len) as f64 > max_allowed_diff {
                    continue;
                }
                let dist = levenshtein(&candidate, key);
                if has_stopword_edge && dist > 0 {
                    continue;
                }
                let lev_score = dist as f64 / max_len;
                let phonetic = candidate.bytes().all(|b| b.is_ascii_alphabetic())
                    && key.bytes().all(|b| b.is_ascii_alphabetic())
                    && soundex_code(&candidate) == soundex_code(key);
                let score = if phonetic {
                    (lev_score + 0.05) * 0.5
                } else {
                    lev_score
                };
                if score > threshold {
                    continue;
                }
                let distinctive = target.contains(['.', '_', '-', '/'])
                    || target.chars().skip(1).any(char::is_uppercase)
                    || target.chars().all(|c| !c.is_lowercase());
                if !(dist == 0 || n > 1 || distinctive) {
                    continue;
                }
                let better = match best_window {
                    None => true,
                    Some((_, _, _, _, prev_dist, prev_score)) => {
                        dist < prev_dist || (dist == prev_dist && score < prev_score)
                    }
                };
                if better {
                    best_window = Some((n, lead_punct, target.as_str(), trail_punct, dist, score));
                }
            }
        }

        if let Some((consumed, lead, rep, trail, _, _)) = best_window {
            result.push(format!("{lead}{rep}{trail}"));
            i += consumed;
        } else {
            result.push(words[i].to_string());
            i += 1;
        }
    }

    let mut out = String::new();
    if leading_ws {
        out.push(' ');
    }
    out.push_str(&result.join(" "));
    if trailing_ws {
        out.push(' ');
    }
    out
}

fn post_process_text(text: &str, custom_words: &[String]) -> String {
    let no_fillers = clean_fillers(text);
    if no_fillers.is_empty() {
        return no_fillers;
    }
    let with_paths = normalize_spoken_code_paths(&no_fillers);
    apply_custom_words(&with_paths, custom_words)
}

/// True when a space must separate `prev` from `next`.
fn needs_space(prev: &str, next: &str) -> bool {
    let Some(last) = prev.chars().next_back() else {
        return false;
    };
    let Some(first) = next.chars().next() else {
        return false;
    };
    !last.is_whitespace() && !first.is_whitespace() && !PUNCT.contains(first)
}

impl Dictation {
    pub fn begin(text: &str, selection: Range<usize>) -> Dictation {
        Self::begin_with_vocab(text, selection, Vec::new())
    }

    pub fn begin_with_vocab(
        text: &str,
        selection: Range<usize>,
        mut extra_words: Vec<String>,
    ) -> Dictation {
        for &w in DEFAULT_DEV_WORDS {
            extra_words.push(w.to_string());
        }
        let after = text[selection.end..].to_owned();
        Dictation {
            before: text[..selection.start].to_owned(),
            after_view: after.clone(),
            after,
            range: selection,
            settled: String::new(),
            volatile: String::new(),
            custom_words: extra_words,
        }
    }

    pub fn apply(&mut self, event: &VoiceEvent) {
        match event {
            VoiceEvent::Final(text) => {
                let cleaned = post_process_text(text, &self.custom_words);
                let seg = self.segment(&cleaned, &self.settled);
                self.settled.push_str(&seg);
                self.volatile.clear();
            }
            VoiceEvent::Volatile(text) => {
                let cleaned = clean_fillers(text);
                self.volatile = self.segment(&cleaned, &self.settled);
            }
            VoiceEvent::Replace { settled, volatile } => {
                let cleaned_settled = post_process_text(settled, &self.custom_words);
                let cleaned_volatile = clean_fillers(volatile);
                self.settled = self.segment(&cleaned_settled, "");
                self.volatile = self.segment(&cleaned_volatile, &self.settled);
            }
            _ => return,
        }
        self.after_view = if self.is_empty() {
            self.after.clone()
        } else if needs_space(&self.dictated_tail(), &self.after) {
            format!(" {}", self.after)
        } else {
            self.after.clone()
        };
    }

    /// `text` with the joining space needed after the words so far.
    fn segment(&self, text: &str, settled: &str) -> String {
        let first = settled.is_empty();
        let text = if first || settled.ends_with(char::is_whitespace) { text.trim_start() } else { text };
        if text.is_empty() || text.trim().is_empty() {
            return String::new();
        }
        let prev = if first { &self.before } else { settled };
        if needs_space(prev, text) {
            format!(" {text}")
        } else {
            text.to_owned()
        }
    }

    fn dictated_tail(&self) -> String {
        format!("{}{}", self.settled, self.volatile)
    }

    pub fn view(&self) -> DictationView<'_> {
        DictationView {
            before: &self.before,
            settled: &self.settled,
            volatile: &self.volatile,
            after: &self.after_view,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.settled.is_empty() && self.volatile.is_empty()
    }

    /// The text to put in place of the original range, that range, and the
    /// cursor offset in the full new text. `None` when nothing was dictated.
    pub fn finish(mut self) -> Option<(String, Range<usize>, usize)> {
        if !self.volatile.is_empty() {
            let tail = post_process_text(&self.volatile, &self.custom_words);
            let seg = self.segment(&tail, &self.settled);
            self.settled.push_str(&seg);
            self.volatile.clear();
        }
        if self.is_empty() {
            return None;
        }
        let dictated = self.settled.len();
        let cursor = self.range.start + dictated;
        let mut replacement = self.settled;
        replacement.push_str(&self.after_view[..self.after_view.len() - self.after.len()]);
        Some((replacement, self.range, cursor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, sel: Range<usize>, events: &[VoiceEvent]) -> Dictation {
        let mut d = Dictation::begin(text, sel);
        for e in events {
            d.apply(e);
        }
        d
    }

    fn fin(s: &str) -> VoiceEvent {
        VoiceEvent::Final(s.into())
    }

    /// Full text after finishing, plus the cursor.
    fn result(text: &str, sel: Range<usize>, events: &[VoiceEvent]) -> (String, usize) {
        let (rep, range, cursor) = run(text, sel, events).finish().unwrap();
        let mut out = text.to_owned();
        out.replace_range(range, &rep);
        (out, cursor)
    }

    #[test]
    fn empty_composer_gets_just_the_words() {
        assert_eq!(
            result("", 0..0, &[fin("Run the tests")]),
            ("Run the tests".into(), 13)
        );
    }

    #[test]
    fn adds_space_after_existing_text() {
        assert_eq!(result("Please", 6..6, &[fin("fix it")]).0, "Please fix it");
    }

    #[test]
    fn no_double_space() {
        assert_eq!(result("Please ", 7..7, &[fin("fix it")]).0, "Please fix it");
        assert_eq!(result("", 0..0, &[fin(" Run")]).0, "Run");
    }

    #[test]
    fn joins_segments() {
        let evs = [fin("Run the tests"), fin("for the module.")];
        assert_eq!(result("", 0..0, &evs).0, "Run the tests for the module.");
        let evs = [fin("Run the tests"), fin(" for the module.")];
        assert_eq!(result("", 0..0, &evs).0, "Run the tests for the module.");
    }

    #[test]
    fn no_double_space_between_segments() {
        let evs = [fin("Run the tests "), fin(" for the module.")];
        assert_eq!(result("", 0..0, &evs).0, "Run the tests for the module.");
        let d = run("", 0..0, &[fin("Run "), VoiceEvent::Volatile(" the".into())]);
        assert_eq!(d.view().volatile, "the");
    }

    #[test]
    fn punctuation_segment_has_no_space() {
        assert_eq!(result("", 0..0, &[fin("Done"), fin(".")]).0, "Done.");
    }

    #[test]
    fn inserts_mid_text_with_space_after() {
        let (text, cursor) = result("abcd", 2..2, &[fin("x")]);
        assert_eq!(text, "ab x cd");
        assert_eq!(cursor, 4);
    }

    #[test]
    fn replaces_selection() {
        assert_eq!(
            result("keep DROP keep", 5..9, &[fin("new")]).0,
            "keep new keep"
        );
    }

    #[test]
    fn volatile_replaced_then_settled() {
        let d = run(
            "",
            0..0,
            &[
                VoiceEvent::Volatile("fo".into()),
                VoiceEvent::Volatile("for the".into()),
            ],
        );
        assert_eq!(d.view().volatile, "for the");
        let d = run(
            "",
            0..0,
            &[
                VoiceEvent::Volatile("for the".into()),
                fin("for the build"),
                VoiceEvent::Level(0.5),
            ],
        );
        assert_eq!(d.view().volatile, "");
        assert_eq!(d.view().settled, "for the build");
    }

    #[test]
    fn volatile_kept_on_finish() {
        let evs = [fin("Run"), VoiceEvent::Volatile("the tests".into())];
        assert_eq!(result("", 0..0, &evs).0, "Run the tests");
    }

    #[test]
    fn nothing_dictated_finishes_none() {
        assert!(run("abc", 1..1, &[VoiceEvent::Ready]).finish().is_none());
        assert!(run("abc", 1..1, &[fin("  ")]).finish().is_none());
    }

    #[test]
    fn inserts_after_multibyte_text() {
        let t = "héllo 🙂";
        let (text, cursor) = result(t, t.len()..t.len(), &[fin("ok")]);
        assert_eq!(text, "héllo 🙂 ok");
        assert_eq!(cursor, text.len());
    }

    #[test]
    fn view_shows_spacing() {
        let d = run("ab", 2..2, &[fin("x")]);
        let v = d.view();
        assert_eq!((v.before, v.settled, v.after), ("ab", " x", ""));
        let d = run("abcd", 2..2, &[fin("x")]);
        assert_eq!(d.view().after, " cd");
    }

    #[test]
    fn strips_standalone_filler_words_without_touching_real_words() {
        assert_eq!(
            result("", 0..0, &[fin("um, fix the uh umbrella error")]).0,
            "fix the umbrella error"
        );
        assert_eq!(
            result("", 0..0, &[fin("Um, check the build uh.")]).0,
            "Check the build."
        );
        assert!(run("", 0..0, &[fin("um uh erm")]).finish().is_none());
    }

    #[test]
    fn normalizes_spoken_extensions_and_matches_project_vocab() {
        let mut d = Dictation::begin_with_vocab(
            "",
            0..0,
            vec!["sidebar.rs".into(), "afriyie_hair".into(), "monitor_view.rs".into()],
        );
        d.apply(&fin("check sidebar dot rs and afriyie hair in gpui"));
        let (out, _) = d.finish().map(|(rep, _, c)| (rep, c)).unwrap();
        assert_eq!(out, "check sidebar.rs and afriyie_hair in GPUI");
    }

    #[test]
    fn replace_events_update_settled_and_volatile_cleanly() {
        let mut d = Dictation::begin("", 0..0);
        d.apply(&VoiceEvent::Replace {
            settled: "Run cargo".into(),
            volatile: "test".into(),
        });
        assert_eq!(d.view().settled, "Run cargo");
        assert_eq!(d.view().volatile, " test");
        d.apply(&VoiceEvent::Replace {
            settled: "Run cargo test.".into(),
            volatile: String::new(),
        });
        assert_eq!(d.finish().unwrap().0, "Run cargo test.");
    }
}
