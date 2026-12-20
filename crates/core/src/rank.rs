//! How much an agent's permission mode lets it do, so a thread an agent
//! creates or messages never gets to do more than the agent asking. Ported
//! from T3 Code, which ranks its own modes: approval-required, then
//! auto-accept-edits, then auto, then full-access. Chat has no mode of its own
//! above the agents', so each agent's own modes are read through a table for
//! the agents Chat ships; a mode not in it can't be compared with anything.

use crate::agent::AgentSpec;

/// How much a mode lets an agent do without asking, narrowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

/// `mode`'s rank on `agent`, for the agents Chat ships; `None` when Chat
/// can't tell what the mode allows.
pub fn rank(agent: &AgentSpec, mode: &str) -> Option<Rank> {
    if agent.uses_claude_adapter() {
        match mode {
            "default" | "plan" => Some(Rank::ApprovalRequired),
            "acceptEdits" => Some(Rank::AutoAcceptEdits),
            "bypassPermissions" => Some(Rank::FullAccess),
            _ => None,
        }
    } else if agent.uses_codex_adapter() {
        match mode {
            "read-only" => Some(Rank::ApprovalRequired),
            "auto" => Some(Rank::Auto),
            "full-access" => Some(Rank::FullAccess),
            _ => None,
        }
    } else if agent.is_chatgpt() {
        // Chat's own provider. Build edits and runs commands without asking,
        // inside the person's permission rules, which no mode sets aside.
        // Plan changes nothing. A thread saved under an earlier build's
        // names ranks as what it reopens as.
        match mode {
            "build" | "code" => Some(Rank::Auto),
            "plan" | "explore" | "chat" => Some(Rank::ApprovalRequired),
            _ => None,
        }
    } else {
        None
    }
}

/// The modes `agent` offers, for the agents Chat ships, to choose from before
/// a session has said: nothing for other agents.
pub fn known_modes(agent: &AgentSpec) -> Vec<String> {
    let modes: &[&str] = if agent.uses_claude_adapter() {
        &["default", "acceptEdits", "plan", "bypassPermissions"]
    } else if agent.uses_codex_adapter() {
        &["read-only", "auto", "full-access"]
    } else if agent.is_chatgpt() {
        &["build", "plan"]
    } else {
        &[]
    };
    modes.iter().map(|m| m.to_string()).collect()
}

/// Plan mode: it may look but not change. A plan-mode caller can't make a
/// thread that may change things, whatever its rank.
pub fn is_plan(agent: &AgentSpec, mode: &str) -> bool {
    (agent.uses_claude_adapter() && mode == "plan") || (agent.is_chatgpt() && matches!(mode, "plan" | "explore" | "chat"))
}

fn denied(mode: &str, caller: &str) -> String {
    format!("mode_escalation_denied: mode {mode} would allow more than your own mode, {caller}.")
}

/// The mode a thread an agent creates runs in: the one asked for, or the
/// caller's own, never broader than the caller's. An inherited mode the target
/// agent doesn't have steps down to the broadest one it has below; one asked
/// for by name is refused instead. A mode that can't be ranked is only carried
/// unchanged to the same agent, and only a full-access caller may ask for one.
pub fn child_mode(caller: (&AgentSpec, &str), target: &AgentSpec, target_modes: &[String], asked: Option<&str>) -> Result<String, String> {
    let (caller_agent, caller_mode) = caller;
    let caller_rank = rank(caller_agent, caller_mode);
    let same_agent = caller_agent == target;
    let plan = is_plan(caller_agent, caller_mode);
    match asked {
        Some(mode) => {
            if !target_modes.is_empty() && !target_modes.iter().any(|m| m == mode) {
                return Err(format!("{} has no mode {mode}. Use one of: {}.", target.name, target_modes.join(", ")));
            }
            if same_agent && mode == caller_mode {
                return Ok(mode.to_owned());
            }
            match (caller_rank, rank(target, mode)) {
                (_, None) if caller_rank == Some(Rank::FullAccess) => Ok(mode.to_owned()),
                (Some(mine), Some(theirs)) if theirs <= mine && !(plan && !is_plan(target, mode)) => Ok(mode.to_owned()),
                _ => Err(denied(mode, caller_mode)),
            }
        }
        None => {
            if same_agent {
                return Ok(caller_mode.to_owned());
            }
            let Some(mine) = caller_rank else {
                return Err(format!("Your mode, {caller_mode}, can't be compared with {}'s modes; start the thread on your own agent.", target.name));
            };
            target_modes
                .iter()
                .filter_map(|m| rank(target, m).map(|r| (r, m)))
                .filter(|(r, m)| *r <= mine && !(plan && !is_plan(target, m)))
                .max_by_key(|(r, _)| *r)
                .map(|(_, m)| m.clone())
                .ok_or_else(|| format!("{} has no mode within yours, {caller_mode}.", target.name))
        }
    }
}

/// Whether an agent may send to, stop or cancel a thread: only when that
/// thread's mode allows no more than the caller's.
pub fn may_touch(caller: (&AgentSpec, &str), target: (&AgentSpec, &str)) -> bool {
    if caller.0 == target.0 && caller.1 == target.1 {
        return true;
    }
    match (rank(caller.0, caller.1), rank(target.0, target.1)) {
        (Some(mine), Some(theirs)) => theirs <= mine,
        (Some(Rank::FullAccess), None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentSpec;

    fn claude() -> AgentSpec {
        AgentSpec { name: "Claude Code".into(), command: "npx".into(), args: vec!["-y".into(), "@agentclientprotocol/claude-agent-acp".into()], backend: Default::default() }
    }
    fn codex() -> AgentSpec {
        AgentSpec { name: "Codex".into(), command: "npx".into(), args: vec!["-y".into(), "@agentclientprotocol/codex-acp".into()], backend: Default::default() }
    }
    fn custom() -> AgentSpec {
        AgentSpec { name: "Mine".into(), command: "my-agent".into(), args: Vec::new(), backend: Default::default() }
    }
    fn modes(list: &[&str]) -> Vec<String> {
        list.iter().map(|m| m.to_string()).collect()
    }

    #[test]
    fn known_modes_are_ranked() {
        assert_eq!(rank(&claude(), "default"), Some(Rank::ApprovalRequired));
        assert_eq!(rank(&claude(), "plan"), Some(Rank::ApprovalRequired));
        assert_eq!(rank(&claude(), "acceptEdits"), Some(Rank::AutoAcceptEdits));
        assert_eq!(rank(&claude(), "bypassPermissions"), Some(Rank::FullAccess));
        assert_eq!(rank(&codex(), "read-only"), Some(Rank::ApprovalRequired));
        assert_eq!(rank(&codex(), "auto"), Some(Rank::Auto));
        assert_eq!(rank(&codex(), "full-access"), Some(Rank::FullAccess));
        assert_eq!(rank(&custom(), "default"), None);
    }

    #[test]
    fn the_shipped_agents_modes_are_known_before_they_connect() {
        assert_eq!(known_modes(&claude()), ["default", "acceptEdits", "plan", "bypassPermissions"]);
        assert_eq!(known_modes(&codex()), ["read-only", "auto", "full-access"]);
        assert!(known_modes(&custom()).is_empty());
    }

    #[test]
    fn a_child_inherits_its_callers_rank() {
        let all = modes(&["default", "acceptEdits", "plan", "bypassPermissions"]);
        assert_eq!(child_mode((&claude(), "acceptEdits"), &claude(), &all, None), Ok("acceptEdits".into()));
    }

    #[test]
    fn asking_for_more_than_the_caller_is_refused() {
        let all = modes(&["default", "acceptEdits", "plan", "bypassPermissions"]);
        let refused = child_mode((&claude(), "default"), &claude(), &all, Some("bypassPermissions")).unwrap_err();
        assert!(refused.contains("mode_escalation_denied"), "{refused}");
        assert_eq!(child_mode((&claude(), "bypassPermissions"), &claude(), &all, Some("default")), Ok("default".into()));
    }

    #[test]
    fn an_inherited_mode_steps_down_on_another_agent() {
        let codex_modes = modes(&["read-only", "auto", "full-access"]);
        assert_eq!(child_mode((&claude(), "acceptEdits"), &codex(), &codex_modes, None), Ok("read-only".into()));
        assert!(child_mode((&claude(), "acceptEdits"), &codex(), &codex_modes, Some("auto")).is_err());
        assert_eq!(child_mode((&claude(), "bypassPermissions"), &codex(), &codex_modes, None), Ok("full-access".into()));
    }

    #[test]
    fn an_unrankable_mode_only_carries_to_the_same_agent() {
        let mine = modes(&["yolo", "careful"]);
        assert_eq!(child_mode((&custom(), "yolo"), &custom(), &mine, None), Ok("yolo".into()));
        assert!(child_mode((&custom(), "yolo"), &claude(), &modes(&["default"]), None).is_err());
        assert!(child_mode((&claude(), "default"), &custom(), &mine, Some("yolo")).is_err());
        assert_eq!(child_mode((&claude(), "bypassPermissions"), &custom(), &mine, Some("yolo")), Ok("yolo".into()));
    }

    #[test]
    fn plan_cannot_make_a_default_thread() {
        let all = modes(&["default", "acceptEdits", "plan", "bypassPermissions"]);
        assert!(is_plan(&claude(), "plan") && !is_plan(&claude(), "default"));
        assert!(child_mode((&claude(), "plan"), &claude(), &all, Some("default")).is_err());
        assert_eq!(child_mode((&claude(), "plan"), &claude(), &all, None), Ok("plan".into()));
    }

    #[test]
    fn chats_own_provider_ranks_build_as_auto_and_plan_as_looking_only() {
        let openai = AgentSpec::chatgpt("OpenAI");
        assert_eq!((rank(&openai, "build"), rank(&openai, "plan")), (Some(Rank::Auto), Some(Rank::ApprovalRequired)));
        assert_eq!(known_modes(&openai), ["build", "plan"]);
        assert!(is_plan(&openai, "plan") && !is_plan(&openai, "build"));
        // What earlier builds called its modes ranks as what a saved thread reopens as.
        assert_eq!((rank(&openai, "code"), rank(&openai, "explore"), rank(&openai, "chat")), (Some(Rank::Auto), Some(Rank::ApprovalRequired), Some(Rank::ApprovalRequired)));
        let both = modes(&["build", "plan"]);
        // A caller that must ask before it edits can start a thread that plans, never one that builds.
        assert_eq!(child_mode((&claude(), "default"), &openai, &both, None), Ok("plan".into()));
        assert!(child_mode((&claude(), "default"), &openai, &both, Some("build")).is_err());
        assert!(child_mode((&claude(), "acceptEdits"), &openai, &both, Some("build")).is_err());
        assert_eq!(child_mode((&claude(), "bypassPermissions"), &openai, &both, None), Ok("build".into()));
        assert_eq!(child_mode((&codex(), "auto"), &openai, &both, Some("build")), Ok("build".into()));
        // A planning thread starts only threads that plan, on any agent; a building one may do either.
        assert_eq!(child_mode((&openai, "plan"), &openai, &both, None), Ok("plan".into()));
        assert!(child_mode((&openai, "plan"), &openai, &both, Some("build")).is_err());
        assert!(child_mode((&openai, "plan"), &claude(), &modes(&["default", "acceptEdits", "plan", "bypassPermissions"]), Some("default")).is_err());
        assert_eq!(child_mode((&openai, "build"), &openai, &both, Some("plan")), Ok("plan".into()));
        assert_eq!(child_mode((&openai, "build"), &codex(), &modes(&["read-only", "auto", "full-access"]), None), Ok("auto".into()));
        assert!(may_touch((&openai, "build"), (&openai, "plan")) && !may_touch((&openai, "plan"), (&openai, "build")));
    }

    #[test]
    fn a_thread_above_the_caller_cannot_be_touched() {
        assert!(!may_touch((&claude(), "default"), (&claude(), "bypassPermissions")));
        assert!(may_touch((&claude(), "acceptEdits"), (&claude(), "acceptEdits")));
        assert!(may_touch((&claude(), "bypassPermissions"), (&codex(), "auto")));
        assert!(!may_touch((&claude(), "default"), (&custom(), "anything")));
        assert!(may_touch((&custom(), "same"), (&custom(), "same")));
    }
}
