//! Whether a tool call goes ahead, asks first, or is refused.
//!
//! The answer comes from ordered rules, each an action, a resource pattern
//! and an effect. For one resource the last rule that matches decides, so a
//! later, narrower rule overrides an earlier, broader one. A call may name
//! several resources: one that is denied denies the call, otherwise one that
//! asks makes it ask, otherwise it is allowed.
//!
//! The layers, in order, as OpenCode's are: the defaults, the mode's own
//! rules (Plan denies edits but to its plans folder), the person's rules for
//! every project, their rules for this project, then their rules for the
//! mode. Approvals saved with "Allow always" are kept apart from those: they
//! settle a question and never override a rule that denies.
//!
//! The matching follows OpenCode's (`permission/policy.ts`, `util/wildcard.ts`)
//! so rules written for one read the same in the other. What differs is the
//! host: Chat's file tools reach only inside a project's folders.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Allow,
    Ask,
    Deny,
}

impl Effect {
    pub const ALL: [Effect; 3] = [Effect::Allow, Effect::Ask, Effect::Deny];
    pub fn id(self) -> &'static str {
        match self {
            Effect::Allow => "allow",
            Effect::Ask => "ask",
            Effect::Deny => "deny",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub action: String,
    pub resource: String,
    pub effect: Effect,
}

impl Rule {
    pub fn new(action: &str, resource: &str, effect: Effect) -> Self {
        Self { action: action.into(), resource: resource.into(), effect }
    }
}

/// The actions the built-in tools ask about, for a rule editor to offer.
/// `*` stands for all of them; a rule may name any other action too.
pub const ACTIONS: [&str; 21] = [
    "*",
    "read",
    "edit",
    "shell",
    "external_directory",
    "glob",
    "grep",
    "git",
    "webfetch",
    "skill",
    "subagent",
    "question",
    "todo",
    "thread",
    "browser",
    "worktree",
    "command_output",
    "job",
    "wait",
    "websearch",
    "mcp_resource",
];

/// The actions whose resources are file paths, matched the way the disk
/// matches names.
const PATH_ACTIONS: [&str; 2] = ["read", "edit"];

/// Whether `action`'s resources are compared without regard to case: file
/// paths where the volume ignores it, everything on Windows.
pub fn ignores_case(action: &str) -> bool {
    if PATH_ACTIONS.contains(&action) { cfg!(any(target_os = "macos", windows)) } else { cfg!(windows) }
}

/// Whether the whole of `input` fits `pattern`: `*` is any run of
/// characters, slashes and line breaks included, `?` is exactly one, and
/// everything else is itself. Backslashes read as slashes on both sides. A
/// pattern ending in ` *` also fits its own start, so `git status *` covers
/// a bare `git status`.
pub fn matches(input: &str, pattern: &str, ignore_case: bool) -> bool {
    let tidy = |text: &str| {
        let text = text.replace('\\', "/");
        if ignore_case { text.to_lowercase().chars().collect::<Vec<char>>() } else { text.chars().collect() }
    };
    let (input, pattern) = (tidy(input), tidy(pattern));
    if glob(&input, &pattern) {
        return true;
    }
    pattern.ends_with(&[' ', '*']) && glob(&input, &pattern[..pattern.len() - 2])
}

fn glob(input: &[char], pattern: &[char]) -> bool {
    let (mut i, mut p) = (0, 0);
    // Where the last `*` was, and how much of the input it has taken so far.
    let mut star: Option<(usize, usize)> = None;
    while i < input.len() {
        if p < pattern.len() && (pattern[p] == '?' || (pattern[p] != '*' && pattern[p] == input[i])) {
            i += 1;
            p += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, i));
            p += 1;
        } else if let Some((at, taken)) = star {
            p = at + 1;
            i = taken + 1;
            star = Some((at, taken + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// A pattern that fits every resource: `*`, or `* *`.
fn universal(pattern: &str) -> bool {
    let stars = pattern.strip_suffix(" *").unwrap_or(pattern);
    !stars.is_empty() && stars.chars().all(|c| c == '*')
}

/// What Chat starts from: OpenCode's own defaults.
pub fn defaults() -> Vec<Rule> {
    vec![
        Rule::new("*", "*", Effect::Allow),
        Rule::new("read", "*.env", Effect::Ask),
        Rule::new("read", "*.env.*", Effect::Ask),
        Rule::new("read", "*.env.example", Effect::Allow),
    ]
}

/// Where a rule came from, for saying why something was decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    /// The rules that come with the mode (or a subagent's role).
    Mode,
    Global,
    Project,
    /// The person's rules for the mode, last of all.
    ModeOverride,
    /// An approval saved with "Allow always".
    Saved,
    /// A choice made in Settings, such as turning web search off.
    Setting,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Default => "Chat's defaults",
            Source::Mode => "the mode's own rules",
            Source::Global => "your rules for all projects",
            Source::Project => "this project's rules",
            Source::ModeOverride => "your rules for this mode",
            Source::Saved => "an approval saved for this project",
            Source::Setting => "a choice in Settings",
        }
    }
}

/// What one tool call needs permission for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub action: String,
    /// Everything it would touch, each checked on its own.
    pub resources: Vec<String>,
    /// The patterns "Allow always" would save. Empty when nothing narrower
    /// than a blanket approval would cover it again.
    pub save: Vec<String>,
    /// It couldn't be worked out what this does (a shell script with
    /// `eval`, say). As in OpenCode it is refused if any rule for its action
    /// denies, since that rule can't be checked against it, and otherwise
    /// decided as written, with nothing to save for "Allow always".
    pub unverifiable: Option<String>,
}

impl Request {
    pub fn new(action: &str, resources: Vec<String>) -> Self {
        Self { action: action.into(), save: resources.clone(), resources, unverifiable: None }
    }
    pub fn saving(mut self, save: Vec<String>) -> Self {
        self.save = save;
        self
    }
}

/// Why a call was refused without asking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub action: String,
    pub resource: String,
    /// The rule that decided, and where it is from. None when no rule could
    /// be checked against it at all.
    pub rule: Option<(Source, Rule)>,
    pub reason: Option<String>,
}

impl Blocked {
    /// What to tell the model and show on the card.
    pub fn text(&self) -> String {
        match (&self.reason, &self.rule) {
            (Some(reason), _) => reason.clone(),
            (None, Some((source, rule))) => format!(
                "Blocked by a permission rule in {}: {} `{}` is denied (rule `{} {} deny`).",
                source.name(),
                self.action,
                self.resource,
                rule.action,
                rule.resource
            ),
            (None, None) => format!("Blocked: {} `{}` is denied.", self.action, self.resource),
        }
    }
}

/// What has to be asked before a call goes ahead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asking {
    /// What needs a yes: each action with the resources that asked.
    pub items: Vec<(String, Vec<String>)>,
    /// What "Allow always" would save, as (action, pattern). Empty when it
    /// isn't offered.
    pub save: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask(Asking),
    Deny(Blocked),
}

/// The rules in force for one project, in one mode, at one moment.
#[derive(Clone, Debug)]
pub struct Policy {
    rules: Vec<(Source, Rule)>,
    grants: Vec<Rule>,
    /// What a refusal by one of the mode's own rules says, in place of naming the rule.
    mode_reason: Option<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self::new(&[], &[], &[])
    }
}

/// The rules a policy is made of, in the order they apply.
#[derive(Clone, Copy, Default)]
pub struct Layers<'a> {
    pub mode: &'a [Rule],
    pub global: &'a [Rule],
    pub project: &'a [Rule],
    pub mode_override: &'a [Rule],
    pub grants: &'a [Grant],
}

impl Policy {
    pub fn new(global: &[Rule], project: &[Rule], grants: &[Grant]) -> Self {
        Self::layered(Layers { global, project, grants, ..Layers::default() })
    }

    pub fn layered(layers: Layers) -> Self {
        let layer = |source: Source, rules: &[Rule]| rules.to_vec().into_iter().map(move |rule| (source, rule));
        Self {
            rules: layer(Source::Default, &defaults())
                .chain(layer(Source::Mode, layers.mode))
                .chain(layer(Source::Global, layers.global))
                .chain(layer(Source::Project, layers.project))
                .chain(layer(Source::ModeOverride, layers.mode_override))
                .collect(),
            grants: layers.grants.iter().map(|g| Rule::new(&g.action, &g.resource, Effect::Allow)).collect(),
            mode_reason: None,
        }
    }

    /// Say `reason` when one of the mode's own rules refuses something.
    pub fn with_mode_reason(mut self, reason: impl Into<String>) -> Self {
        self.mode_reason = Some(reason.into());
        self
    }

    /// Whether every resource of `action` is denied, so a tool for it isn't
    /// worth offering. A narrower rule that allows or asks keeps it reachable,
    /// as does an approval that could settle an ask (OpenCode's
    /// `isActionDenied`).
    pub fn is_action_denied(&self, action: &str) -> bool {
        let mut reachable: Vec<Effect> = vec![Effect::Ask];
        for (_, rule) in &self.rules {
            if !matches(action, &rule.action, cfg!(windows)) {
                continue;
            }
            if universal(&rule.resource) {
                reachable.clear();
            }
            if !reachable.contains(&rule.effect) {
                reachable.push(rule.effect);
            }
        }
        if reachable.contains(&Effect::Ask) && self.grants.iter().any(|g| matches(action, &g.action, cfg!(windows))) {
            reachable.push(Effect::Allow);
        }
        reachable == [Effect::Deny]
    }

    /// The rules as they apply, in order, with where each is from.
    pub fn rules(&self) -> &[(Source, Rule)] {
        &self.rules
    }

    fn last<'a>(rules: impl DoubleEndedIterator<Item = &'a Rule>, action: &str, resource: &str) -> Option<&'a Rule> {
        let fold = ignores_case(action);
        rules.rev().find(|rule| matches(action, &rule.action, cfg!(windows)) && matches(resource, &rule.resource, fold))
    }

    /// The effect for one resource and the rule that gave it. Nothing
    /// matching means ask. A saved approval turns an ask into an allow and
    /// leaves a deny or an allow as it is.
    pub fn evaluate(&self, action: &str, resource: &str) -> (Effect, Option<(Source, Rule)>) {
        let configured = self.rules.iter().rev().find(|(_, rule)| Self::last(std::iter::once(rule), action, resource).is_some());
        match configured {
            Some((source, rule)) if rule.effect != Effect::Ask => (rule.effect, Some((*source, rule.clone()))),
            asked => match Self::last(self.grants.iter(), action, resource) {
                Some(grant) => (Effect::Allow, Some((Source::Saved, grant.clone()))),
                None => (Effect::Ask, asked.map(|(source, rule)| (*source, rule.clone()))),
            },
        }
    }

    pub fn allows(&self, action: &str, resource: &str) -> bool {
        self.evaluate(action, resource).0 == Effect::Allow
    }

    /// Whether some resource of `action` could come out denied. A rule that
    /// covers everything replaces whatever came before it.
    pub fn has_deny(&self, action: &str) -> bool {
        let mut reachable = false;
        for (_, rule) in &self.rules {
            if !matches(action, &rule.action, cfg!(windows)) {
                continue;
            }
            if universal(&rule.resource) {
                reachable = rule.effect == Effect::Deny;
            } else {
                reachable |= rule.effect == Effect::Deny;
            }
        }
        reachable
    }

    /// Decide a call from everything it asks for.
    pub fn decide(&self, requests: &[Request]) -> Decision {
        let mut asking = Asking::default();
        let mut savable = true;
        for request in requests {
            let mut asked = Vec::new();
            for resource in &request.resources {
                match self.evaluate(&request.action, resource) {
                    (Effect::Deny, rule) => {
                        let reason = self.mode_reason.clone().filter(|_| rule.as_ref().is_some_and(|(source, _)| *source == Source::Mode));
                        return Decision::Deny(Blocked { action: request.action.clone(), resource: resource.clone(), rule, reason });
                    }
                    (Effect::Ask, _) => asked.push(resource.clone()),
                    (Effect::Allow, _) => {}
                }
            }
            if let Some(why) = &request.unverifiable {
                // A rule that denies can't be checked against what couldn't be read.
                if self.has_deny(&request.action) {
                    return Decision::Deny(Blocked {
                        action: request.action.clone(),
                        resource: request.resources.first().cloned().unwrap_or_default(),
                        rule: None,
                        reason: Some(format!(
                            "Blocked: this command can't be checked against the {} rules that deny ({why}). Write it as plain commands, without eval or other \
                             dynamic execution.",
                            request.action
                        )),
                    });
                }
                // Decided as written, as OpenCode does; only "Allow always" has nothing to save.
                if !asked.is_empty() {
                    savable = false;
                    asking.items.push((request.action.clone(), asked));
                }
                continue;
            }
            if !asked.is_empty() {
                savable &= !request.save.is_empty();
                asking.save.extend(request.save.iter().map(|pattern| (request.action.clone(), pattern.clone())));
                asking.items.push((request.action.clone(), asked));
            }
        }
        if asking.items.is_empty() {
            return Decision::Allow;
        }
        if !savable {
            asking.save.clear();
        }
        asking.save.dedup();
        Decision::Ask(asking)
    }
}

/// An approval saved with "Allow always": an action and a pattern, allowed
/// in one project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub action: String,
    pub resource: String,
}

/// One project's own rules and saved approvals.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectRules {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<Grant>,
}

/// Everything kept: the person's rules for every project, and each
/// project's own, by what the project's threads are filed under.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    /// The person's rules for one mode, by its id, applied after everything
    /// but saved approvals (OpenCode's `agent.<name>.permission`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub modes: BTreeMap<String, Vec<Rule>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, ProjectRules>,
    /// Whether the person allowed web search when first asked: unasked
    /// until then. Off denies `websearch` over every rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websearch: Option<bool>,
}

/// The rules and saved approvals, shared by every thread and window, and
/// kept in `permissions.json` beside the settings. Nothing in a project's
/// own files is read into it: a repository can't grant itself anything.
pub struct Store {
    path: Option<PathBuf>,
    state: Mutex<(Saved, Option<SystemTime>)>,
}

/// The app's own store.
pub fn shared() -> Arc<Store> {
    static SHARED: std::sync::OnceLock<Arc<Store>> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| Arc::new(Store::open(crate::settings::dir().map(|dir| dir.join("permissions.json"))))).clone()
}

impl Store {
    /// The store kept at `path`; with no path, one that lasts as long as it does.
    pub fn open(path: Option<PathBuf>) -> Self {
        let store = Self { path, state: Mutex::default() };
        store.refresh(&mut store.state.lock().unwrap());
        store
    }

    pub fn memory() -> Arc<Self> {
        Arc::new(Self::open(None))
    }

    fn modified(path: &Path) -> Option<SystemTime> {
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    /// Read the file again if another window or build wrote it since.
    fn refresh(&self, state: &mut (Saved, Option<SystemTime>)) {
        let Some(path) = &self.path else { return };
        let modified = Self::modified(path);
        if modified == state.1 {
            return;
        }
        state.0 = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        state.1 = modified;
    }

    fn change(&self, change: impl FnOnce(&mut Saved)) {
        let mut state = self.state.lock().unwrap();
        self.refresh(&mut state);
        change(&mut state.0);
        state.0.projects.retain(|_, project| !project.rules.is_empty() || !project.grants.is_empty());
        let Some(path) = &self.path else { return };
        let written = (|| -> anyhow::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let beside = path.with_extension("json.tmp");
            std::fs::write(&beside, serde_json::to_vec_pretty(&state.0)?)?;
            std::fs::rename(&beside, path)?;
            Ok(())
        })();
        match written {
            Ok(()) => state.1 = Self::modified(path),
            Err(e) => eprintln!("chat: couldn't save the permission rules: {e}"),
        }
    }

    /// Everything kept, to show and edit.
    pub fn saved(&self) -> Saved {
        let mut state = self.state.lock().unwrap();
        self.refresh(&mut state);
        state.0.clone()
    }

    /// The rules in force for `project` now, with no mode's rules.
    pub fn policy(&self, project: &str) -> Policy {
        self.policy_in(project, "", &[])
    }

    /// The rules in force for `project` in the mode `mode`, whose own rules are `rules`.
    pub fn policy_in(&self, project: &str, mode: &str, rules: &[Rule]) -> Policy {
        let saved = self.saved();
        let own = saved.projects.get(project).cloned().unwrap_or_default();
        let overrides = saved.modes.get(mode).cloned().unwrap_or_default();
        let mut policy = Policy::layered(Layers { mode: rules, global: &saved.rules, project: &own.rules, mode_override: &overrides, grants: &own.grants });
        if saved.websearch == Some(false) {
            policy.rules.push((Source::Setting, Rule::new("websearch", "*", Effect::Deny)));
        }
        policy
    }

    /// Whether web search was allowed when the person was asked, if they were.
    pub fn websearch(&self) -> Option<bool> {
        self.saved().websearch
    }

    /// Allow web search, turn it off, or forget the answer so the next search asks.
    pub fn set_websearch(&self, allowed: Option<bool>) {
        self.change(|saved| saved.websearch = allowed);
    }

    /// Save approvals for `project`, each once.
    pub fn grant(&self, project: &str, grants: &[(String, String)]) {
        if grants.is_empty() {
            return;
        }
        self.change(|saved| {
            let kept = &mut saved.projects.entry(project.to_string()).or_default().grants;
            for (action, resource) in grants {
                let grant = Grant { action: action.clone(), resource: resource.clone() };
                if !kept.contains(&grant) {
                    kept.push(grant);
                }
            }
        });
    }

    /// Take back one saved approval.
    pub fn revoke(&self, project: &str, grant: &Grant) {
        self.change(|saved| {
            if let Some(project) = saved.projects.get_mut(project) {
                project.grants.retain(|kept| kept != grant);
            }
        });
    }

    /// Replace the rules for every project (`None`) or for one.
    pub fn set_rules(&self, project: Option<&str>, rules: Vec<Rule>) {
        self.change(|saved| match project {
            None => saved.rules = rules,
            Some(project) => saved.projects.entry(project.to_string()).or_default().rules = rules,
        });
    }

    /// Replace the person's rules for one mode, by its id.
    pub fn set_mode_rules(&self, mode: &str, rules: Vec<Rule>) {
        self.change(|saved| {
            if rules.is_empty() {
                saved.modes.remove(mode);
            } else {
                saved.modes.insert(mode.to_string(), rules);
            }
        });
    }

    /// Back to Chat's defaults: the person's rules go, everywhere or in one
    /// project, and with a project's rules its saved approvals.
    pub fn reset(&self, project: Option<&str>) {
        self.change(|saved| match project {
            None => saved.rules.clear(),
            Some(project) => {
                saved.projects.remove(project);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(action: &str, resource: &str, effect: Effect) -> Rule {
        Rule::new(action, resource, effect)
    }

    #[test]
    fn a_pattern_fits_the_whole_value_the_way_opencodes_does() {
        // util/wildcard.ts: `*` crosses slashes and lines, `?` is one character, the rest is literal.
        for (input, pattern, fits) in [
            ("src/a/b.rs", "*", true),
            ("src/a/b.rs", "src/*", true),
            ("src/a/b.rs", "src/*.rs", true),
            ("src/a/b.rs", "*.ts", false),
            ("src/a/b.rs", "src/a/b.r?", true),
            ("src/a/b.rs", "src/a/b.?", false),
            ("src/a/b.rs", "a/b.rs", false),
            ("a.b", "a+b", false),
            ("a+b", "a+b", true),
            ("file(1).txt", "file(1).txt", true),
            ("x[1]", "x[1]", true),
            ("one\ntwo", "one*", true),
            (".env", "*.env", true),
            ("deploy/.env", "*.env", true),
            ("deploy/.env.production", "*.env.*", true),
            (".environment", "*.env", false),
            ("src\\a.rs", "src/a.rs", true),
            ("src/a.rs", "src\\*", true),
            // A shell prefix covers the bare command, and only at a word's end.
            ("git status", "git status *", true),
            ("git status --short", "git status *", true),
            ("git statusx", "git status *", false),
            ("git stash", "git status *", false),
            ("anything at all", "* *", true),
            ("word", "* *", true),
            ("", "*", true),
            ("", "?", false),
        ] {
            assert_eq!(matches(input, pattern, false), fits, "{input:?} against {pattern:?}");
        }
        assert!(matches("SRC/A.rs", "src/*", true) && !matches("SRC/A.rs", "src/*", false));
        assert!(universal("*") && universal("**") && universal("* *") && !universal("a*") && !universal("* * *") && !universal(""));
    }

    #[test]
    fn the_last_rule_that_matches_decides_and_the_defaults_guard_env_files() {
        let policy = Policy::default();
        for (action, resource, effect) in [
            ("read", "src/lib.rs", Effect::Allow),
            ("read", ".env", Effect::Ask),
            ("read", "deploy/.env", Effect::Ask),
            ("read", ".env.local", Effect::Ask),
            ("read", "deploy/.env.production", Effect::Ask),
            ("read", ".env.example", Effect::Allow),
            ("read", "deploy/.env.example", Effect::Allow),
            ("read", ".envrc", Effect::Allow),
            ("read", "environment.rs", Effect::Allow),
            ("edit", ".env", Effect::Allow),
            ("edit", "src/lib.rs", Effect::Allow),
            ("shell", "cargo test", Effect::Allow),
            ("webfetch", "https://example.com/a", Effect::Allow),
        ] {
            assert_eq!(policy.evaluate(action, resource).0, effect, "{action} {resource}");
        }
        // Later layers override earlier ones; within a layer, later rules do.
        let global = [rule("shell", "*", Effect::Ask), rule("shell", "git status *", Effect::Allow), rule("shell", "git push *", Effect::Deny)];
        let project = [rule("shell", "git push *", Effect::Ask), rule("edit", "docs/*", Effect::Deny), rule("edit", "docs/notes.md", Effect::Allow)];
        let policy = Policy::new(&global, &project, &[]);
        for (action, resource, effect, source) in [
            ("shell", "cargo test", Effect::Ask, Source::Global),
            ("shell", "git status", Effect::Allow, Source::Global),
            ("shell", "git status --short", Effect::Allow, Source::Global),
            ("shell", "git push origin main", Effect::Ask, Source::Project),
            ("edit", "docs/a.md", Effect::Deny, Source::Project),
            ("edit", "docs/notes.md", Effect::Allow, Source::Project),
            ("edit", "src/a.rs", Effect::Allow, Source::Default),
        ] {
            let (got, by) = policy.evaluate(action, resource);
            assert_eq!((got, by.map(|(source, _)| source)), (effect, Some(source)), "{action} {resource}");
        }
        // Nothing matching at all asks: only with the defaults taken out of the picture.
        let bare = Policy { rules: Vec::new(), grants: Vec::new(), mode_reason: None };
        assert_eq!(bare.evaluate("read", "a"), (Effect::Ask, None));
        // File paths ignore case where the disk does; commands never do here.
        let cased = Policy::new(&[rule("read", "Secrets/*", Effect::Deny), rule("shell", "Make *", Effect::Deny)], &[], &[]);
        assert_eq!(cased.evaluate("read", "secrets/key").0 == Effect::Deny, cfg!(any(target_os = "macos", windows)));
        assert_eq!(cased.evaluate("shell", "make all").0 == Effect::Deny, cfg!(windows));
    }

    #[test]
    fn several_resources_take_the_strictest_answer_and_a_saved_approval_never_beats_a_deny() {
        let global = [rule("shell", "*", Effect::Ask), rule("shell", "rm *", Effect::Deny), rule("edit", "*.lock", Effect::Ask)];
        let policy = Policy::new(&global, &[], &[]);
        let shell = |resources: &[&str]| Request::new("shell", resources.iter().map(|r| r.to_string()).collect());
        // One denied resource denies the call; otherwise one that asks makes it ask.
        let Decision::Deny(blocked) = policy.decide(&[shell(&["cargo test", "rm -rf target"])]) else { panic!() };
        assert_eq!((blocked.resource.as_str(), blocked.rule.as_ref().map(|(s, r)| (*s, r.resource.as_str()))), ("rm -rf target", Some((Source::Global, "rm *"))));
        assert!(blocked.text().contains("rm *") && blocked.text().contains("all projects"), "{}", blocked.text());
        let Decision::Ask(asking) = policy.decide(&[shell(&["cargo test", "cargo fmt"]).saving(vec!["cargo test *".into(), "cargo fmt *".into()])]) else { panic!() };
        assert_eq!(asking.items, [("shell".to_string(), vec!["cargo test".to_string(), "cargo fmt".to_string()])]);
        assert_eq!(asking.save, [("shell".to_string(), "cargo test *".to_string()), ("shell".to_string(), "cargo fmt *".to_string())]);
        assert_eq!(policy.decide(&[Request::new("edit", vec!["src/a.rs".into()]), Request::new("read", vec!["src/a.rs".into()])]), Decision::Allow);
        // Only what asked is asked about; the rest of the call was already allowed.
        let Decision::Ask(asking) = policy.decide(&[Request::new("read", vec!["Cargo.lock".into()]), Request::new("edit", vec!["Cargo.lock".into(), "a.rs".into()])])
        else {
            panic!()
        };
        assert_eq!(asking.items, [("edit".to_string(), vec!["Cargo.lock".to_string()])]);

        // Saved approvals settle an ask, here and only for what they cover.
        let grants = [Grant { action: "shell".into(), resource: "cargo test *".into() }, Grant { action: "shell".into(), resource: "rm *".into() }];
        let policy = Policy::new(&global, &[], &grants);
        assert_eq!(policy.evaluate("shell", "cargo test -p core").0, Effect::Allow);
        assert_eq!(policy.evaluate("shell", "cargo test -p core").1.unwrap().0, Source::Saved);
        assert_eq!(policy.evaluate("shell", "cargo build").0, Effect::Ask);
        assert_eq!(policy.evaluate("shell", "rm -rf target").0, Effect::Deny, "a deny that is configured stands whatever was saved");
        // No pattern worth saving means "Allow always" isn't offered for the call at all.
        let Decision::Ask(asking) = policy.decide(&[shell(&["cargo build"]).saving(Vec::new())]) else { panic!() };
        assert!(asking.save.is_empty());
    }

    #[test]
    fn what_cant_be_read_is_decided_as_written_or_refused_where_a_deny_might_apply() {
        let opaque = |command: &str| Request { unverifiable: Some("it uses eval".into()), ..Request::new("shell", vec![command.into()]).saving(Vec::new()) };
        // As OpenCode does: allowed by the defaults, so it runs, with nothing to save.
        assert_eq!(Policy::default().decide(&[opaque("eval \"$CMD\"")]), Decision::Allow);
        // Where the rules ask, it asks, and "Allow always" isn't offered.
        let asking = Policy::new(&[rule("shell", "*", Effect::Ask)], &[], &[]);
        let Decision::Ask(asked) = asking.decide(&[opaque("eval x")]) else { panic!() };
        assert!(asked.save.is_empty() && asked.items[0].1 == ["eval x"]);
        // With a deny for shell anywhere, it can't be shown not to be that: refused.
        let strict = Policy::new(&[rule("shell", "git push *", Effect::Deny)], &[], &[]);
        assert!(strict.has_deny("shell") && !Policy::default().has_deny("shell"));
        let Decision::Deny(blocked) = strict.decide(&[opaque("eval x")]) else { panic!() };
        assert!(blocked.rule.is_none() && blocked.text().contains("can't be checked"), "{}", blocked.text());
        // A later rule for everything replaces the deny: nothing of it is left to evade.
        let lifted = Policy::new(&[rule("shell", "git push *", Effect::Deny), rule("shell", "*", Effect::Allow)], &[], &[]);
        assert!(!lifted.has_deny("shell"));
        assert!(Policy::new(&[rule("*", "*", Effect::Deny)], &[], &[]).has_deny("shell"));
    }

    #[test]
    fn layers_apply_in_opencodes_order_and_a_wholly_denied_action_is_known() {
        // The mode's own rules come after the defaults and before the person's, whose mode rules come last.
        let plan = [rule("question", "*", Effect::Allow), rule("edit", "*", Effect::Deny), rule("edit", "/plans/*", Effect::Allow)];
        let policy = Policy::layered(Layers { mode: &plan, ..Layers::default() }).with_mode_reason("Plan mode edits only its plans folder.");
        assert_eq!(policy.evaluate("edit", "src/a.rs").0, Effect::Deny);
        assert_eq!(policy.evaluate("edit", "/plans/next.md").0, Effect::Allow);
        assert_eq!(policy.evaluate("shell", "touch x").0, Effect::Allow, "a mode is rules, not a sandbox: shell follows them");
        let Decision::Deny(blocked) = policy.decide(&[Request::new("edit", vec!["src/a.rs".into()])]) else { panic!() };
        assert_eq!(blocked.text(), "Plan mode edits only its plans folder.");
        // Narrow allows keep an action reachable; nothing but denies, from a rule for everything on, makes it wholly denied.
        assert!(!policy.is_action_denied("edit") && !policy.is_action_denied("shell"));
        let explore = [rule("*", "*", Effect::Deny), rule("read", "*", Effect::Allow), rule("read", "*.env", Effect::Ask)];
        let explore = Policy::layered(Layers { mode: &explore, ..Layers::default() });
        assert!(explore.is_action_denied("edit") && explore.is_action_denied("question") && !explore.is_action_denied("read"));
        // The person's rules come after the mode's: like OpenCode, they can open Plan up.
        let opened = Policy::layered(Layers { mode: &plan, global: &[rule("edit", "docs/*", Effect::Allow)], ..Layers::default() });
        assert_eq!(opened.evaluate("edit", "docs/a.md"), (Effect::Allow, Some((Source::Global, rule("edit", "docs/*", Effect::Allow)))));
        let overridden = Policy::layered(Layers { mode: &plan, mode_override: &[rule("edit", "*", Effect::Ask)], ..Layers::default() });
        assert_eq!(overridden.evaluate("edit", "src/a.rs").1.unwrap().0, Source::ModeOverride);
        // A saved approval keeps an action that would ask reachable.
        let asks = Policy::new(&[rule("webfetch", "*", Effect::Ask), rule("webfetch", "*", Effect::Deny)], &[], &[]);
        assert!(asks.is_action_denied("webfetch"));
    }

    #[test]
    fn rules_and_approvals_are_kept_per_project_and_read_back() {
        let dir = std::env::temp_dir().join(format!("chat-permissions-{}-{}", std::process::id(), crate::model::now_ms()));
        let path = dir.join("permissions.json");
        let store = Store::open(Some(path.clone()));
        assert_eq!(store.saved(), Saved::default());
        store.set_rules(None, vec![rule("shell", "*", Effect::Ask)]);
        store.set_rules(Some("/work/one"), vec![rule("edit", "vendor/*", Effect::Deny)]);
        store.grant("/work/one", &[("shell".into(), "cargo test *".into()), ("shell".into(), "cargo test *".into())]);
        store.grant("/work/one", &[("edit".into(), "vendor/x.rs".into())]);
        let one = store.policy("/work/one");
        assert_eq!(one.evaluate("shell", "cargo test").0, Effect::Allow);
        assert_eq!(one.evaluate("edit", "vendor/x.rs").0, Effect::Deny, "saved after the fact, and still denied");
        // Another project has the global rules and none of this one's approvals.
        let two = store.policy("/work/two");
        assert_eq!((two.evaluate("shell", "cargo test").0, two.evaluate("edit", "vendor/x.rs").0), (Effect::Ask, Effect::Allow));

        // A restart, or another window: the same answers from the file.
        let again = Store::open(Some(path.clone()));
        assert_eq!(again.saved(), store.saved());
        assert_eq!(again.saved().projects["/work/one"].grants.len(), 2, "each approval once");
        assert_eq!(again.policy("/work/one").evaluate("shell", "cargo test --all").0, Effect::Allow);
        // Taken back in one place, gone in the other the next time it looks.
        again.revoke("/work/one", &Grant { action: "shell".into(), resource: "cargo test *".into() });
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(store.policy("/work/one").evaluate("shell", "cargo test").0, Effect::Ask);
        store.reset(Some("/work/one"));
        assert!(store.saved().projects.is_empty() && store.saved().rules.len() == 1);
        // Rules for a mode come last, and are kept apart from everyone's.
        store.set_mode_rules("plan", vec![rule("shell", "*", Effect::Ask)]);
        assert_eq!(store.policy_in("/work/one", "plan", &[]).evaluate("shell", "ls").0, Effect::Ask);
        assert_eq!(store.policy_in("/work/one", "build", &[]).evaluate("shell", "ls").0, Effect::Ask, "the global shell ask still applies");
        store.set_mode_rules("plan", Vec::new());
        store.reset(None);
        assert_eq!(Store::open(Some(path)).saved(), Saved::default());
        let _ = std::fs::remove_dir_all(dir);
    }
}
