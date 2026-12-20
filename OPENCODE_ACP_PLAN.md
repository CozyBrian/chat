# Use OpenCode as Chat's coding engine

> **Inactive alternative.** The selected approach is the [native Rust coding agent](NATIVE_CODING_AGENT_PLAN.md). Follow that handoff for implementation.

**Agent handoff:** For OpenCode behavior inside Chat, implement this plan instead of building the native tool loop in `NATIVE_CODING_AGENT_PLAN.md`. Add **OpenCode** as a first-class ACP agent alongside Claude Code, Codex and native ChatGPT. Keep the native ChatGPT sign-in and existing threads intact. The user stays in Chat's Rust/GPUI workspace. OpenCode owns model selection, project instructions, agent behavior, permissions, tools, context management and model history for OpenCode sessions.

Reference: [OpenCode V2 ACP contract](https://opencode.ai/docs/cli/acp/). Verify capabilities against the installed executable. This approach needs OpenCode installed and uses its provider connections. If a hard requirement is to use Chat’s existing OAuth session without a separate OpenCode connection, use the native plan instead.

## 1. Prove the integration

- Inspect `crates/core/src/agent.rs` (`AgentSpec`, `connect_with`, `run`, `ask_once`), the `src/workspace.rs` connection branch, settings persistence and existing ACP fixtures. Trace any Claude/Codex-specific initialization. Reuse the generic ACP path.
- Add `Self::new("OpenCode", "opencode", &["acp"])` in `AgentSpec::defaults()` alongside the ACP entries. Make it discoverable for existing installations too; preserve saved indices, custom entries, disabled agents and existing thread associations. Do not route through `is_chatgpt()`.
- Resolve `opencode` with Chat’s GUI shell PATH logic or an explicit executable path. If unavailable show install instructions and Retry. Never run a shell built from a project string. Launch the executable with `acp` as a separate argument. Stdout is exclusively ACP JSON-RPC, stderr is diagnostic. No HTTP server setup or terminal emulation needed.
- In a disposable project, connect, initialize, start a session, select an enabled OpenAI model and ask it to read a fixture. Verify the actual result before polishing UI. If generic ACP already handles a feature, test it rather than writing another adapter.

## 2. Connect the user's ChatGPT plan

- OpenCode uses its own saved credentials. If already connected, use the models it advertises. Otherwise provide **Connect provider** opening an interactive terminal running `opencode auth login`, then choose OpenAI → Sign in with ChatGPT. Reconnect after success. Do not import or relay Chat's Keychain tokens.
- For negotiated ACP terminal auth, advertise `auth.terminal` only if supported end to end. Launch `opencode acp --login` interactively, wait for success and initialize a fresh ACP process. Do not send a terminal auth method to `authenticate`. Surface `auth_required` with a retry action. Never collect passwords or codes in chat text.
- Clearly distinguish an OpenCode connection from native ChatGPT. Do not silently switch a native thread or copy its history to another provider.

## 3. Make it feel native

- Pass the active project/worktree’s absolute `cwd` plus explicitly chosen absolute `additionalDirectories` when supported. Keep session IDs tied to the correct project. OpenCode loads that directory’s configuration, agents, commands, skills, plugins and MCP servers. Inspect existing Chat-injected MCP servers for conflicts; do not inject Claude-specific configuration.
- Populate the existing selectors from ACP `model`, `mode` and `effort` options. Display advertised primary agents such as Plan and Build when available. Send `session/set_config_option` and honor `config_option_update`, including late provider updates. Use exact returned values; no fixed model list or fabricated modes.
- Map streamed messages, tool calls and updates into existing Chat events and tool cards. Merge updates by tool call ID. Render diffs, command output, file locations and errors. Let OpenCode execute operations exactly once. Never execute a second local command by interpreting its output.
- Forward permission requests with the returned option IDs and diff previews. Respect OpenCode’s configured permission policy. Route cancellation and dismissal correctly. Show questions via the existing form UI only if supported. Keep `ask_once` and unattended tasks off this tool-enabled path unless a genuinely tool-free configuration is enforced; rejecting permission prompts alone does not prevent pre-approved actions.
- Wire file mentions and images using negotiated ACP prompt capabilities. Expose commands and skills from `available_commands_update`, including `/compact`. Surface usage, retry and compaction status. Group child tool activity by `_meta["opencode/child-session"]` when present; preserve full prefixed tool IDs.

## 4. Preserve continuity

- Save the OpenCode session ID on the Chat thread. On reopen, use `session/resume` when retaining Chat's transcript or `session/load` to rebuild it from replay. Never append replay twice. A different project or missing session needs a visible recovery choice.
- Allow one active prompt per session. Queue follow-ups in Chat. Send `session/cancel` on Stop, resolve pending permissions, and end the UI run once. Closing a tab may detach/close a session; do not call `session/delete` as normal cleanup.
- After a process crash, reconnect and restore history. Do not automatically retransmit the last prompt or rerun commands. Keep per-thread process ownership initially if that matches Chat's existing ACP design.

## 5. Verify

Use existing ACP fixtures to test argv, saved-agent compatibility, model changes, partial tool updates, permissions, cancellation, auth recovery and replay. Run `cargo test -p chat-core`, `cargo check -p chat` and applicable workspace tests. With the owner’s connected OpenCode account, verify in a throwaway Git repo:

1. Open Chat → OpenCode → select the ChatGPT-backed model. Ask for a plan using an advertised planning agent. Confirm no unintended edits.
2. Switch to the coding agent. Ask it to diagnose a failing test, edit the source and rerun the test. Verify actual on-disk changes, output and diff in Chat.
3. With project permissions configured to ask, deny an edit and verify nothing changed. Cancel an active command and send another prompt.
4. Reopen Chat and confirm thread continuity without duplicates. Confirm native ChatGPT and other ACP threads still open.

Report what worked live versus only in fixtures. Completion means real OpenCode-driven coding from Chat's native interface, not just an entry in a dropdown.
