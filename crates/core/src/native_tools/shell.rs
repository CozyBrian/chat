//! Reading a command for what it really runs, so permission rules are
//! checked against that and not against the name on the outside.
//!
//! A command comes as a program and its arguments. Most are what they say.
//! Some carry other commands inside: `sh -c '…'` holds a script, `env`,
//! `timeout` and the like run whatever follows them. Those are opened, and
//! each command found inside is checked on its own, as OpenCode's scanner
//! does for a command line (`shell/scan.ts`, `shell/parse.ts`).
//!
//! A script is read only as far as it can be read for certain: plain
//! commands joined by `;`, `&&`, `||` and pipes, with quoting and
//! redirections. Anything that decides what runs while it runs (`eval`,
//! `$(…)`, a variable as the command's name, loops, functions, here-documents)
//! isn't guessed at. The whole command is then unverifiable: it is asked
//! about that once, or refused where a rule that denies might apply to it.
use std::path::Path;

/// One plain command found in a script: its words with the quoting taken
/// off, and where its output and input are pointed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Simple {
    pub words: Vec<String>,
    pub redirects: Vec<Redirect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redirect {
    /// Whether the target is written to.
    pub write: bool,
    pub target: String,
}

/// Why a script couldn't be read for certain.
pub type Opaque = &'static str;

const KEYWORDS: &[&str] =
    &["if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "function", "select", "{", "}", "[["];

/// Split a POSIX shell script into the plain commands it runs, in order.
#[allow(unused_assignments)]
pub fn scan(script: &str) -> Result<Vec<Simple>, Opaque> {
    if script.len() > 64 * 1024 {
        return Err("the script is too long to check");
    }
    let chars: Vec<char> = script.chars().collect();
    let mut commands = Vec::new();
    let mut current = Simple::default();
    // The word being read, and whether anything (even an empty quote) began it.
    let (mut word, mut begun) = (String::new(), false);
    // A redirection waiting for the word that is its target.
    let mut pending: Option<bool> = None;
    let mut i = 0;
    macro_rules! end_word {
        () => {
            if begun {
                let text = std::mem::take(&mut word);
                begun = false;
                match pending.take() {
                    Some(write) => current.redirects.push(Redirect { write, target: text }),
                    None => current.words.push(text),
                }
            }
        };
    }
    macro_rules! end_command {
        () => {
            end_word!();
            if pending.is_some() {
                return Err("a redirection has no target");
            }
            if !current.words.is_empty() || !current.redirects.is_empty() {
                commands.push(std::mem::take(&mut current));
            }
        };
    }
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\'' => {
                begun = true;
                i += 1;
                loop {
                    match chars.get(i) {
                        None => return Err("a quote is never closed"),
                        Some('\'') => break,
                        Some(c) => word.push(*c),
                    }
                    i += 1;
                }
            }
            '"' => {
                begun = true;
                i += 1;
                loop {
                    match chars.get(i) {
                        None => return Err("a quote is never closed"),
                        Some('"') => break,
                        Some('\\') if chars.get(i + 1).is_some_and(|c| "$`\"\\\n".contains(*c)) => {
                            i += 1;
                            if chars[i] != '\n' {
                                word.push(chars[i]);
                            }
                        }
                        Some('`') => return Err("it runs a command inside backquotes"),
                        Some('$') if chars.get(i + 1) == Some(&'(') => return Err("it runs a command inside $(…)"),
                        Some(c) => word.push(*c),
                    }
                    i += 1;
                }
            }
            '\\' => match next {
                None => return Err("it ends in a backslash"),
                Some('\n') => i += 1,
                Some(escaped) => {
                    begun = true;
                    word.push(escaped);
                    i += 1;
                }
            },
            '`' => return Err("it runs a command inside backquotes"),
            '$' if next == Some('(') => return Err("it runs a command inside $(…)"),
            '$' if next == Some('\'') || next == Some('"') => return Err("it uses a quoting form that isn't read here"),
            '(' | ')' => return Err("it uses a subshell or a function"),
            '<' | '>' if next == Some('(') => return Err("it uses process substitution"),
            '<' if next == Some('<') => return Err("it uses a here-document"),
            '#' if !begun => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            ' ' | '\t' => {
                end_word!();
            }
            '\n' | ';' => {
                if c == ';' && next == Some(';') {
                    return Err("it uses a case statement");
                }
                end_command!();
            }
            '&' if next == Some('&') => {
                end_command!();
                i += 1;
            }
            '&' if next == Some('>') => {
                // `&>file`: both streams to a file.
                end_word!();
                if pending.replace(true).is_some() {
                    return Err("a redirection has no target");
                }
                i += if chars.get(i + 2) == Some(&'>') { 2 } else { 1 };
            }
            '&' => {
                end_command!();
            }
            '|' => {
                end_command!();
                if matches!(next, Some('|') | Some('&')) {
                    i += 1;
                }
            }
            '<' | '>' => {
                // A number right before it names the stream, and isn't an argument.
                if begun && !word.is_empty() && word.chars().all(|c| c.is_ascii_digit()) && chars.get(i.wrapping_sub(1)).is_some_and(|c| c.is_ascii_digit()) {
                    word.clear();
                    begun = false;
                }
                end_word!();
                let mut skip = 0;
                if c == '>' && matches!(next, Some('>') | Some('|')) {
                    skip = 1;
                }
                if chars.get(i + 1 + skip) == Some(&'&') {
                    // `2>&1`, `>&2`, `<&3`, `>&-`: a stream pointed at another stream.
                    let mut j = i + 2 + skip;
                    let from = j;
                    while chars.get(j).is_some_and(|c| c.is_ascii_digit() || *c == '-') {
                        j += 1;
                    }
                    if j == from {
                        return Err("it redirects to something that isn't read here");
                    }
                    i = j;
                    continue;
                }
                if pending.replace(c == '>').is_some() {
                    return Err("a redirection has no target");
                }
                i += skip;
            }
            c => {
                begun = true;
                word.push(c);
            }
        }
        i += 1;
    }
    end_command!();
    for command in &mut commands {
        // `NAME=value` before a command sets its environment and isn't the command.
        let assignments = command.words.iter().take_while(|word| assignment(word)).count();
        if assignments == command.words.len() && !command.words.is_empty() {
            // Only assignments: nothing runs.
            command.words.clear();
            continue;
        }
        command.words.drain(..assignments);
        let Some(head) = command.words.first() else { continue };
        if KEYWORDS.contains(&head.as_str()) {
            return Err("it uses a compound command (if, for, while, a function or a block)");
        }
        if head.contains('$') {
            return Err("the command's name comes from a variable");
        }
    }
    commands.retain(|command| !command.words.is_empty() || !command.redirects.is_empty());
    Ok(commands)
}

fn assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit()),
        None => false,
    }
}

/// The program's name without where it is.
fn base(program: &str) -> &str {
    Path::new(program).file_name().and_then(|name| name.to_str()).unwrap_or(program)
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "ash"];

/// A command as it really runs: every plain command it comes to, the files
/// its redirections write and read, and why it couldn't all be read, if it
/// couldn't.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Analysis {
    /// Each command that runs, as argv. A wrapper that was opened isn't here;
    /// what it runs is; nor is a plain change of folder, which is in `directories`.
    pub commands: Vec<Vec<String>>,
    pub redirects: Vec<Redirect>,
    /// Folders a `cd`, `pushd` or `chdir` changes to, as written; `~` for home.
    pub directories: Vec<String>,
    pub opaque: Option<Opaque>,
}

/// Open `argv` as far as it can be opened.
pub fn analyze(argv: &[String]) -> Analysis {
    let mut analysis = Analysis::default();
    open(argv, 0, &mut analysis);
    analysis
}

fn open(argv: &[String], depth: usize, into: &mut Analysis) {
    let Some(program) = argv.first() else { return };
    if depth > 6 {
        into.opaque.get_or_insert("it nests commands too deeply to check");
        return;
    }
    let name = base(program);
    let rest = &argv[1..];
    // What follows a wrapper's own options is the command it runs.
    let inner = |from: usize, into: &mut Analysis| match rest.get(from..) {
        Some(command) if !command.is_empty() => open(command, depth + 1, into),
        // A wrapper with nothing to run is itself the command.
        _ => into.commands.push(argv.to_vec()),
    };
    match name {
        // A change of folder is checked as where it goes, not as a command (OpenCode's `directoryArgs`).
        "cd" | "pushd" | "chdir" => {
            let args: Vec<&String> = rest.iter().filter(|arg| !arg.starts_with('-') || *arg == "-").collect();
            match args.as_slice() {
                [] => into.directories.push("~".into()),
                [dir] if dir.starts_with('~') => into.directories.push("~".into()),
                [dir] if *dir == "-" || dir.contains('$') => {
                    into.opaque.get_or_insert("it changes to a folder that can't be told from the command");
                    into.commands.push(argv.to_vec());
                }
                [dir] => into.directories.push((*dir).clone()),
                _ => into.commands.push(argv.to_vec()),
            }
        }
        _ if SHELLS.contains(&name) => {
            // `-c`, alone or at the end of a cluster such as `-lc`, takes the next argument as the script.
            let flag = rest.iter().position(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.ends_with('c') && arg.len() > 1);
            let before_script = flag.is_some_and(|at| rest[..at].iter().all(|arg| arg.starts_with('-')));
            match flag.filter(|_| before_script).and_then(|at| rest.get(at + 1)) {
                Some(script) => match scan(script) {
                    Ok(commands) => {
                        for command in commands {
                            into.redirects.extend(command.redirects);
                            open(&command.words, depth + 1, into);
                        }
                    }
                    Err(why) => {
                        into.opaque.get_or_insert(why);
                        into.commands.push(argv.to_vec());
                    }
                },
                // A script file, or an interactive shell: the command as it stands.
                None => into.commands.push(argv.to_vec()),
            }
        }
        "eval" | "source" | "." | "xargs" | "parallel" | "watch" => {
            into.opaque.get_or_insert("it runs a command that is put together while it runs");
            into.commands.push(argv.to_vec());
        }
        "env" => {
            let mut at = 0;
            while let Some(arg) = rest.get(at) {
                match arg.as_str() {
                    "-S" | "--split-string" => {
                        into.opaque.get_or_insert("it runs a command that is put together while it runs");
                        into.commands.push(argv.to_vec());
                        return;
                    }
                    "-u" | "--unset" | "-C" | "--chdir" => at += 2,
                    "--" => {
                        at += 1;
                        break;
                    }
                    arg if arg.starts_with('-') || assignment(arg) => at += 1,
                    _ => break,
                }
            }
            inner(at, into);
        }
        "command" | "builtin" if !rest.first().is_some_and(|arg| arg.starts_with("-v") || arg.starts_with("-V")) => {
            inner(rest.iter().take_while(|arg| arg.starts_with('-')).count(), into)
        }
        "exec" | "nohup" | "time" => inner(rest.iter().take_while(|arg| arg.starts_with('-')).count(), into),
        "nice" => {
            let at = match rest.first().map(String::as_str) {
                Some("-n") | Some("--adjustment") => 2,
                Some(arg) if arg.starts_with('-') => 1,
                _ => 0,
            };
            inner(at, into);
        }
        "timeout" | "gtimeout" => {
            let mut at = 0;
            while let Some(arg) = rest.get(at) {
                match arg.as_str() {
                    "-s" | "--signal" | "-k" | "--kill-after" => at += 2,
                    arg if arg.starts_with('-') => at += 1,
                    _ => break,
                }
            }
            // Then how long, then the command.
            inner(at + 1, into);
        }
        "sudo" | "doas" => {
            let mut at = 0;
            while let Some(arg) = rest.get(at) {
                match arg.as_str() {
                    "-u" | "-g" | "-h" | "-p" | "-C" | "-D" | "-R" | "-T" | "-r" | "-t" | "-U" => at += 2,
                    "--" => {
                        at += 1;
                        break;
                    }
                    arg if arg.starts_with('-') || assignment(arg) => at += 1,
                    _ => break,
                }
            }
            // Running as someone else is itself something to rule on.
            into.commands.push(argv.to_vec());
            if rest.len() > at {
                open(&rest[at..], depth + 1, into);
            }
        }
        "find" => {
            into.commands.push(argv.to_vec());
            // What `-exec` runs is a command too, with the file's name filled in.
            let mut at = 0;
            while at < rest.len() {
                if matches!(rest[at].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                    let end = rest[at + 1..].iter().position(|arg| arg == ";" || arg == "+").map_or(rest.len(), |end| at + 1 + end);
                    if end > at + 1 {
                        open(&rest[at + 1..end], depth + 1, into);
                    }
                    at = end;
                }
                at += 1;
            }
        }
        _ => into.commands.push(argv.to_vec()),
    }
}

/// A word as a person would type it, so a command reads back unambiguously.
pub fn quote(word: &str) -> String {
    let plain = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c));
    if plain { word.to_string() } else { format!("'{}'", word.replace('\'', "'\\''")) }
}

/// The command as a person would type it: what a rule's pattern is matched against.
pub fn spelled(argv: &[String]) -> String {
    argv.iter().map(|word| quote(word)).collect::<Vec<_>>().join(" ")
}

/// The same with the program named without its folder, when it was given
/// with one: a rule about `git` is about `/usr/bin/git` too.
pub fn spelled_bare(argv: &[String]) -> Option<String> {
    let program = argv.first()?;
    let name = base(program);
    (name != program && !name.is_empty()).then(|| std::iter::once(quote(name)).chain(argv[1..].iter().map(|word| quote(word))).collect::<Vec<_>>().join(" "))
}

// A permission prefix names what a command does, so approving `docker ps -a`
// approves `docker ps` rather than all of `docker`. These lists are OpenCode's
// (`shell/parse.ts`): the programs whose prefix is longer than one word.
const TWO_WORD: &[&str] = &[
    "bazel", "brew", "bun", "cargo", "cdk", "cf", "cmake", "composer", "consul", "crictl", "deno", "docker", "eksctl", "firebase", "flyctl", "git", "go",
    "gradle", "helm", "heroku", "hugo", "ip", "kind", "kubectl", "kustomize", "make", "mc", "minikube", "mongosh", "mysql", "mvn", "ng", "npm", "npx", "nvm",
    "nx", "openssl", "pip", "pipenv", "pnpm", "poetry", "podman", "psql", "pulumi", "python", "pyenv", "rake", "rbenv", "redis-cli", "rustup", "serverless",
    "skaffold", "sls", "sst", "swift", "systemctl", "terraform", "tmux", "turbo",
];
const TWO_WORD_MORE: &[&str] = &["ufw", "vault", "vercel", "volta", "wp", "yarn", "python3"];
const THREE_WORD: &[&str] = &["aws", "az", "doctl", "gcloud", "gh", "sfdx"];
const THREE_PAIR: &[&str] = &[
    "bun run", "bun x", "cargo add", "cargo run", "consul kv", "deno task", "docker builder", "docker compose", "docker container", "docker image",
    "docker network", "docker volume", "eksctl create", "git config", "git remote", "git stash", "ip addr", "ip link", "ip netns", "ip route", "kind create",
    "kubectl kustomize", "kubectl rollout", "mc admin", "npm exec", "npm init", "npm run", "npm view", "openssl req", "openssl x509", "pnpm dlx", "pnpm exec",
    "pnpm run", "podman container", "podman image", "pulumi stack", "terraform workspace", "vault auth", "vault kv", "yarn dlx", "yarn run", "cargo xtask",
    "uv run",
];
/// Programs that run whatever they are handed: approving one by its name
/// alone would approve anything.
const RUNS_ANYTHING: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "ash", "fish", "env", "sudo", "doas", "xargs", "eval", "exec", "node", "ruby", "perl", "php", "osascript", "nohup",
    "time", "command", "timeout",
];

/// The pattern "Allow always" would save for a command, or none when no
/// pattern narrower than "anything" would cover it again.
pub fn save_pattern(argv: &[String]) -> Option<String> {
    let head = base(argv.first()?);
    if head.contains(['*', '?', '$']) {
        return None;
    }
    let pair = argv.get(1).map(|second| format!("{head} {second}"));
    let words = if pair.as_deref().is_some_and(|pair| THREE_PAIR.contains(&pair)) || THREE_WORD.contains(&head) {
        3
    } else if TWO_WORD.contains(&head) || TWO_WORD_MORE.contains(&head) || RUNS_ANYTHING.contains(&head) {
        2
    } else {
        1
    };
    if RUNS_ANYTHING.contains(&head) && argv.len() < 2 {
        return None;
    }
    let prefix: Vec<String> = std::iter::once(head.to_string()).chain(argv[1..].iter().cloned()).take(words).collect();
    // A word that is itself a pattern, or an option where a subcommand
    // would be, makes a prefix that says nothing: `git -C *`.
    if prefix.iter().any(|word| word.contains(['*', '?'])) || (words > 1 && prefix[1..].iter().any(|word| word.starts_with('-'))) {
        return None;
    }
    Some(format!("{} *", prefix.iter().map(|word| quote(word)).collect::<Vec<_>>().join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn found(script: &str) -> Vec<Vec<String>> {
        scan(script).unwrap_or_else(|why| panic!("{script}: {why}")).into_iter().map(|c| c.words).collect()
    }

    #[test]
    fn a_script_is_split_into_the_commands_it_runs() {
        assert_eq!(found("cargo test"), [argv(&["cargo", "test"])]);
        assert_eq!(
            found("cd crates/core && cargo test -p core 2>&1 | tail -n 20; echo done"),
            [argv(&["cd", "crates/core"]), argv(&["cargo", "test", "-p", "core"]), argv(&["tail", "-n", "20"]), argv(&["echo", "done"])]
        );
        // Quoting is taken off and keeps a word whole; an operator inside quotes is text.
        assert_eq!(found(r#"git commit -m "fix: a && b; c" --author='A B'"#), [argv(&["git", "commit", "-m", "fix: a && b; c", "--author=A B"])]);
        assert_eq!(found(r"echo a\ b \$HOME '' x"), [argv(&["echo", "a b", "$HOME", "", "x"])]);
        assert_eq!(found("echo one # a comment && rm -rf /\necho two"), [argv(&["echo", "one"]), argv(&["echo", "two"])]);
        assert_eq!(found("A=1 B=two cargo build\nONLY=assignment\nfalse || true &"), [argv(&["cargo", "build"]), argv(&["false"]), argv(&["true"])]);
        // A variable in an argument is still that argument; as the command it is anyone's guess.
        assert_eq!(found("ls $HOME/src \"${DIR}\""), [argv(&["ls", "$HOME/src", "${DIR}"])]);
        // Redirections are kept with what they do; streams pointed at each other aren't files.
        let scanned = scan("cargo build > out.log 2>&1; sort < in.txt >> all.txt; make 2>/dev/null; echo x &> both.txt; echo 2 > two").unwrap();
        let redirects: Vec<Vec<(bool, &str)>> = scanned.iter().map(|c| c.redirects.iter().map(|r| (r.write, r.target.as_str())).collect()).collect();
        assert_eq!(redirects, [vec![(true, "out.log")], vec![(false, "in.txt"), (true, "all.txt")], vec![(true, "/dev/null")], vec![(true, "both.txt")], vec![(true, "two")]]);
        assert_eq!(scanned[4].words, argv(&["echo", "2"]), "a number is a stream only when it touches the arrow");
        assert_eq!(scanned[0].words, argv(&["cargo", "build"]));
        for (script, why) in [
            ("echo $(whoami)", "$(…)"),
            ("echo \"$(cat .env)\"", "$(…)"),
            ("echo `id`", "backquotes"),
            ("eval \"$CMD\"", ""),
            ("$TOOL --run", "variable"),
            ("for f in *.rs; do rm $f; done", "compound"),
            ("if true; then rm x; fi", "compound"),
            ("f() { rm x; }; f", "subshell or a function"),
            ("(cd a && rm x)", "subshell"),
            ("cat <<EOF\nrm\nEOF", "here-document"),
            ("diff <(ls a) <(ls b)", "process substitution"),
            ("echo 'unclosed", "never closed"),
            ("echo >", "no target"),
            ("echo x \\", "backslash"),
        ] {
            match scan(script) {
                // `eval` scans as a plain command; it is opened as one that runs anything.
                Ok(_) => assert!(analyze(&argv(&["sh", "-c", script])).opaque.is_some(), "{script}"),
                Err(reason) => assert!(reason.contains(why), "{script}: {reason}"),
            }
        }
    }

    #[test]
    fn wrappers_are_opened_down_to_what_runs() {
        let runs = |words: &[&str]| analyze(&argv(words)).commands;
        assert_eq!(runs(&["cargo", "test"]), [argv(&["cargo", "test"])]);
        assert_eq!(runs(&["sh", "-c", "cargo fmt && cargo test"]), [argv(&["cargo", "fmt"]), argv(&["cargo", "test"])]);
        assert_eq!(runs(&["/bin/bash", "-lc", "git push"]), [argv(&["git", "push"])]);
        assert_eq!(runs(&["bash", "-e", "-c", "npm test"]), [argv(&["npm", "test"])]);
        assert_eq!(runs(&["env", "-i", "RUST_LOG=debug", "cargo", "run"]), [argv(&["cargo", "run"])]);
        assert_eq!(runs(&["timeout", "-k", "5", "30", "nice", "-n", "5", "make", "all"]), [argv(&["make", "all"])]);
        assert_eq!(runs(&["nohup", "sh", "-c", "env A=1 rm -rf x"]), [argv(&["rm", "-rf", "x"])]);
        assert_eq!(runs(&["sudo", "-u", "root", "rm", "x"]), [argv(&["sudo", "-u", "root", "rm", "x"]), argv(&["rm", "x"])]);
        assert_eq!(
            runs(&["find", ".", "-name", "*.tmp", "-exec", "rm", "{}", ";"]),
            [argv(&["find", ".", "-name", "*.tmp", "-exec", "rm", "{}", ";"]), argv(&["rm", "{}"])]
        );
        // A script file is the command as given; so is a wrapper with nothing to run.
        assert_eq!(runs(&["sh", "build.sh", "-c"]), [argv(&["sh", "build.sh", "-c"])]);
        assert_eq!(runs(&["env"]), [argv(&["env"])]);
        assert_eq!(runs(&["command", "-v", "cargo"]), [argv(&["command", "-v", "cargo"])]);
        // What can't be read is said, and nothing in it is trusted.
        for opaque in [vec!["sh", "-c", "eval \"$X\""], vec!["bash", "-c", "echo $(id)"], vec!["xargs", "rm"], vec!["env", "-S", "rm x"], vec!["sh", "-c", "source ./x"]] {
            assert!(analyze(&argv(&opaque)).opaque.is_some(), "{opaque:?}");
        }
        let redirected = analyze(&argv(&["sh", "-c", "echo hi > src/main.rs"]));
        assert_eq!(redirected.redirects, [Redirect { write: true, target: "src/main.rs".into() }]);
        assert_eq!(spelled(&argv(&["git", "commit", "-m", "it's done"])), r"git commit -m 'it'\''s done'");
        assert_eq!(spelled_bare(&argv(&["/usr/bin/git", "push"])).as_deref(), Some("git push"));
        assert_eq!(spelled_bare(&argv(&["git", "push"])), None);
    }

    #[test]
    fn allow_always_saves_what_the_command_does_not_the_program() {
        for (words, pattern) in [
            (vec!["cargo", "test", "-p", "core"], Some("cargo test *")),
            (vec!["git", "status"], Some("git status *")),
            (vec!["git", "remote", "add", "origin", "x"], Some("git remote add *")),
            (vec!["npm", "run", "build"], Some("npm run build *")),
            (vec!["gh", "pr", "view", "12"], Some("gh pr view *")),
            (vec!["ls", "-la"], Some("ls *")),
            (vec!["/usr/bin/make", "all"], Some("make all *")),
            (vec!["python", "scripts/gen.py", "--all"], Some("python scripts/gen.py *")),
            // Never a pattern that would approve anything the program can be handed.
            (vec!["sh"], None),
            (vec!["bash", "build.sh"], Some("bash build.sh *")),
            (vec!["node", "-e", "x"], None),
            (vec!["git", "-C", "x", "status"], None),
            (vec!["cargo", "*"], None),
        ] {
            assert_eq!(save_pattern(&argv(&words)).as_deref(), pattern, "{words:?}");
        }
    }

    #[test]
    fn a_change_of_folder_is_where_it_goes_not_a_command() {
        let opened = |words: &[&str]| {
            let found = analyze(&argv(words));
            (found.directories, found.commands, found.opaque.is_some())
        };
        assert_eq!(opened(&["sh", "-c", "cd crates/core && cargo test"]), (vec!["crates/core".to_string()], vec![argv(&["cargo", "test"])], false));
        assert_eq!(opened(&["sh", "-c", "cd; ls"]).0, ["~"]);
        assert_eq!(opened(&["sh", "-c", "cd ~/elsewhere && ls"]).0, ["~"]);
        assert!(opened(&["sh", "-c", "cd \"$DIR\" && ls"]).2, "a folder from a variable can't be told");
        assert!(opened(&["sh", "-c", "cd - && ls"]).2);
    }
}
