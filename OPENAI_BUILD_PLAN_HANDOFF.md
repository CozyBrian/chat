# Chat: OpenAI, Build / Plan, permissions, reasoning effort and tool parity

**Active implementation handoff.** Work in `/Users/brian/projects/chat`. The native Rust coding loop is already implemented. This document supersedes the three-mode UI, text-only defaults for project threads and mandatory per-action approvals in `NATIVE_CODING_AGENT_PLAN.md`. Use `/Users/brian/projects/opencode` as a read-only reference, not a dependency. Do not switch to OpenCode ACP. Inspect the live working tree and preserve existing work. Implement the changes, run the checks and report remaining capability gaps by name.

**User-visible target:** choose **OpenAI**, choose a model, adjust **reasoning effort**, and use **Build** or **Plan**. In Build, asking for a fix should produce actual edits and a test run without pressing Apply on every change or Run on every command. Show progress, diffs, errors, Stop and undo. Plan should investigate and discuss the work without changing the project. Switching modes keeps the same thread.

Deliver the interaction changes in sections 1–4 first, verify them, then work through the tool expansion in section 5. Do not defer the immediate UX fixes for the larger tool backlog. Do not stop at a cosmetic rename or present inert tools as implemented.

## 1. Clean up the composer and provider name

Desired compact composer controls, using existing GPUI components rather than a new toolbar:

```text
[ OpenAI · <selected model> · High ▾ ]    [ Build ▾ ]     …     [ Send ]
```

`High` illustrates a selected effort, not a forced default. Both model and effort should be independently clickable. Preserve the current attachment and Stop controls. No permanent second row of provider information.

- Change the native provider's **display name** to `OpenAI` in the picker, saved thread headings, new-thread defaults, Settings sidebar, account page and other app-owned labels. Keep the OpenAI glyph. Keep **Continue with ChatGPT** where it describes the actual OAuth action. Provider name and authentication method are different. Preserve OAuth client registration, redirect, scopes, Keychain service, profile IDs, history tables and serialized backend `chatgpt`. A display rename must not sign anyone out.
- `crates/core/src/chatgpt/mod.rs`: `AGENT` currently says `ChatGPT`. Check `crates/core/src/agent.rs` and **existing** saved agents in `crates/core/src/settings.rs`. Migrate native defaults `ChatGPT`, `ChatGPT (your plan)`, `ChatGPT (native)` by backend identity, not a global string replacement. Preserve custom agent names, ACP commands with similar names, agent order and thread indices. Handle name collisions deterministically. Migrate agent-name-keyed model/effort picks without overwriting unrelated settings. Test an upgrade, not just a clean install.
- `src/workspace/chatgpt_view.rs`: remove the connected-account chip's `Using ChatGPT plan`, mode detail (`Edits and commands require approval` etc.), and `Manage usage` link. Remove the redundant plan/usage card and usage buttons in account preferences as well. Do not replace these with different status badges. A connected idle account needs no chip. Retain sign-in/reconnect/disabled-account recovery, account switching and sign-out in Settings. Use short states such as `Connected` where needed. Keep plan consent at sign-in and actionable quota errors on actual failure. Do not silently switch billing.
- `src/workspace/composer_view.rs`: remove empty separators, padding and the extra row if `chatgpt_chip` has no content. Check `src/workspace/preferences.rs`, `src/workspace.rs`, transcript notices, tooltips, onboarding, README and UI tests for outdated language. No “switch to Explore or Code”, “Use Chat mode”, “Apply once” on ordinary edits, or blanket statement that commands always require approval.
- Verify connected, disconnected, reconnect, narrow window, wide window, new thread and restored thread states. The mode selector and effort control must remain legible when a model has a long name.

## 2. Exactly two public modes

| Behavior | Build | Plan |
| --- | --- | --- |
| New project thread | Default | User-selectable |
| Read, list, search, inspect Git, ask questions, consult docs | Yes, subject to policy | Yes, subject to policy |
| Edit/create/write/patch project files | Automatic by default | Denied |
| Shell | Automatic for ordinary project commands by default | Inspection only; no alternate route to mutations |
| Result | Implement, test, inspect results and iterate | Discuss findings and propose a plan, then wait |

- Replace `Mode::ALL`, public IDs, names, descriptions, registry filters and mode-specific instructions in `crates/core/src/native_tools/mod.rs` and `crates/core/src/chatgpt/driver.rs`. Public choices in order: `build` → Build, `plan` → Plan. Do not create a third public mode. Keep the model, selected effort and transcript when switching.
- Upgrade saved picks: `code → build`, `explore → plan`, old `chat` or old unclassified restored project threads → `plan` rather than silently granting writes. Persist canonical values after migration. New interactive project threads default to Build. Do not accidentally inherit a stale mode from another project. Explicitly handling an old ID on load does not mean continuing to advertise it.
- Keep an internal no-workspace/no-tool capability for `agent::ask_once`, unattended helper tasks and sessions without a project. Never infer project access from a mode string, process cwd, scratch directory or `$HOME`. Plain questions still work; show “Open a project” only when relevant. Hide inapplicable workspace controls rather than showing a third Chat option. Respect existing restrictions on remote/mobile mode escalation.
- Update `Session` initialization, `toolbox`, `pick`, `About::Tools`, `mode_of`, composer attachment handling and `Command::Set`. Remove run-by-run “Continue / Use Chat mode” interstitials. Retain explicit account-history transfer consent (`About::History`) and actual OAuth consent; neither is an edit permission. Reuse an existing project trust decision rather than prompting before each thread.
- In Build, the system instructions must say to use available tools, implement and verify without pausing for routine confirmations, honor explicit user requests to plan only, and respect declines. Remove the old “user approves or declines it each time” prompt and tool descriptions. In Plan, inspect and explain; use structured questions when needed. Switching back to Build alone does not authorize automatic execution of the previous plan. A new prompt such as “implement it” does.
- Build → Plan during a run must invalidate pending write/command permissions and stop outstanding mutating work before acknowledging the downgrade. Ignore stale answers. Keep already applied edits visible.
- OpenCode’s `packages/core/src/plugin/plan.ts` denies project edits and has an exception for explicitly requested plan files in its own plan directory. Default to discussing plans in the conversation. If implementing plan-file export, use a Chat-owned plans directory only on explicit request. Do not write into OpenCode's private state.

## 3. Replace mandatory prompts with OpenCode-style permissions

### Current fault and correct integration point

`crates/core/src/native_tools/edit.rs` and `command.rs` construct `ask: Some(...)` unconditionally. `crates/core/src/chatgpt/driver.rs` tests `if let Some(ask) = &prepared.ask` around line 1070 and blocks for `allow`/`deny`. `Prepared::mutates()` is **separate** and controls write-ahead intent. Preserve that separation. Simply deleting prompts or auto-clicking Allow would bypass the requested policy system.

Use [OpenCode V2 permissions](https://opencode.ai/docs/permissions/) and these files under `/Users/brian/projects/opencode/packages/core/src/` as references: `permission.ts`, `permission/policy.ts`, `permission/saved.ts`, `file-access.ts`, `shell/permissions.ts`, `plugin/agent.ts`, `plugin/plan.ts`, `tool/plugin/{read,edit,write,patch,shell}.ts`. Check live implementations before porting. Avoid v1 examples.

### Rule semantics

Implement a typed Rust policy service shared by native tools. A rule has `action`, `resource` and `effect` (`allow`, `ask`, `deny`). OpenCode’s starting policy is:

```json
[
  {"action":"*","resource":"*","effect":"allow"},
  {"action":"read","resource":"*.env","effect":"ask"},
  {"action":"read","resource":"*.env.*","effect":"ask"},
  {"action":"read","resource":"*.env.example","effect":"allow"}
]
```

1. Use ordered rules: base, built-in agent exceptions, user/global rules, project overrides, then applicable agent-specific overrides. For a resource the **last matching configured rule wins**. Match the whole normalized value: `*` includes slashes, `?` matches one character, everything else is literal. Normalize separators and Windows case. A shell pattern `git status *` also matches `git status`. Test against the reference implementation.
2. A request may check several resources. Any denied resource denies the whole operation; otherwise any ask asks; otherwise allow. A saved approval can satisfy an ask but never a configured deny. A broad automatic allow must not bypass path validation, account boundaries, protected credential stores, mode restrictions, revision checks or cancellation. Restrict untrusted repository config from silently elevating permissions.
3. Map actions consistently: `read_file`/directory reads → `read`; `create_file`, `edit_file`, whole-file writes and patches → `edit`; `run_command` → `shell`; `glob` → requested pattern; `grep` → requested regex; `webfetch` → URL; `websearch` → query; `skill`/`subagent` → ID; `question` → `*`. Give additional tools explicit policy actions. Check every affected path on a patch or rename, including source and destination. Internal paths are normalized project-relative paths; external resources use canonical boundaries. Ensure search and listing cannot return protected file contents before applicable checks.
4. **Build:** ordinary project edits, creation, patching, formatting, builds, tests and commands run automatically with the defaults. No permission events for allowed operations. **Plan:** deny project mutations both when advertising definitions and at execution. Use dedicated read-only operations or verified nonmutating shell invocations; never let a fabricated tool call or a child agent skip the mode policy.
5. Distinguish policy matching from the capabilities of this host. OpenCode V2 defaults to allowing `external_directory` and does not blanket-deny shell in Plan. Chat already limits file access to explicit project roots. Retain those boundaries and the read-only Plan guarantee; document these differences rather than claiming bit-for-bit equivalence. Add a project folder through Chat's existing flow to extend roots. An allowed cwd is not an OS sandbox.
6. Check for hardwired `.env` exclusions in `native_tools/paths.rs` and search helpers. Ordinary `.env`/`.env.*` reads should resolve to ask and `.env.example` to allow under the rules above. Enforce policy **before** reading content, making a preview or returning search snippets. Keep unrelated secret/key protections. Do not expand secret file contents into logs.
7. Shell checks must consider the actual executable and argv, not just the displayed program name. Use canonical command resources, preserving argument boundaries. Inspect compound commands, wrappers, interpreter `-c` and redirections when allowed. Use the OpenCode scanner behavior for unparseable/dynamic shell: fail closed where an applicable deny cannot be evaluated; otherwise ask for this invocation only without saving a broad grant. Do not ask for every unambiguous direct command. Keep process-tree cancellation, clean environment, timeouts and bounded streaming.

### Execution, approvals and settings

- Resolve policy before protected access; where necessary split argument/path resolution from preparing file contents. Carry the exact validated resources and proposed save patterns alongside each action. After preparation, revalidate any changed target before effects. Keep one shared decision path for present and future tools. Tool catalog filtering alone is not authorization.
- `allow`: publish a normal tool card, checkpoint `Item::Intent` before mutations, run, record output and continue. `ask`: show the relevant diff/action **only when required**, with **Allow once / Allow always / Reject** mapped to `once`/`always`/`reject`. Show the scope of a durable grant. Dismissal rejects. `deny`: return a structured blocked result without prompting. Do not try an alternative tool to evade a rejection.
- `always` saves the tool's proposed resource patterns for the current project, not the entire machine. Reuse them across windows and restarts. Show the exact proposed path, command prefix or site. Avoid blanket shell approvals and do not offer Always when no safe reusable pattern exists. Reject cancels other pending requests for that session, not unrelated sessions. Ignore stale answers after cancellation, mode change or account change.
- Add a compact **Settings → Permissions** editor for native project/global rules and saved approvals: inspect effective source, add/edit/reorder/delete patterns, reset to defaults, revoke saved grants. Store ordered rules with stable project IDs using existing Settings/store conventions; keep saved grants separate from configured denies. A user wanting prompts can add `shell / * / ask` or `edit / * / ask` and narrower allow rules after it. No extra always-visible approval controls in the composer.
- Keep `Prepared::mutates()`, normal diff cards, dirty-buffer protection, expected revisions, atomic writes, rollback/undo checks, intent/result checkpoints, crash recovery and Stop. Automatic edit means **apply and show the result**. The user should never have to click Apply to finish a default Build operation.

## 4. Reasoning effort: wire the existing slider to OpenAI

**Why missing:** `src/workspace/composer_view.rs` already renders a control for `Role::Effort`, and `src/workspace/effort.rs` implements its slider. The native driver currently offers only mode and model. `crates/core/src/chatgpt/api.rs` discards supported effort levels when decoding `/v1/models`. This needs an end-to-end driver change, not another slider.

1. Extend `api::Model` and catalog parsing to retain `supported_reasoning_levels` (objects with `effort`, optional description) and `default_reasoning_level` where supplied. Deduplicate nonempty IDs while retaining server ordering. Keep exact wire IDs, friendly display names, and forward compatibility with new IDs. Update model literals, cache serialization/defaults and fixtures. Check the actual account catalog using redacted metadata only. If metadata is absent, use a verified model-specific capability catalog like OpenCode's where available. Do not infer all levels for every model. Explicitly empty/single-choice models should not show a fake slider. Distinguish omitted metadata from known unsupported capability.
2. In `driver.rs` include `Setting { role: Role::Effort, ... }` with stable setting ID `reasoning_effort` for models with an adjustable choice. Expose **Default** plus supported overrides. Reuse existing `Setting`, `Choice`, `Command::Set`, `Event::Settings`, `model_and_effort` and the composer effort button. Do not route native picks through the Codex ACP config. Ensure the slider can be opened and adjusted by keyboard as well as mouse. Display the current choice beside the model.
3. On model/account/catalog changes recompute choices, restore a valid saved pick per model and project, otherwise return to Default. Reject invalid IDs. Snapshot effort with the model for a run; changes during streaming apply to the next prompt. Retain it through Plan ↔ Build, new threads and restart. Keep hidden helper requests at their own defaults.
4. Extend `api::Offer` or the equivalent typed options and **every** body builder, including continuations and request-size checks. Example for a model advertising `high`:

   ```json
   { "reasoning": { "effort": "high" } }
   ```

   Default omits the effort override; never send `"effort":"default"`. Keep `include:["reasoning.encrypted_content"]` independent of effort. Do not inject `configuration_update` input items on the ChatGPT plan route. Verify with `/Users/brian/projects/opencode/packages/core/test/plugin/provider-chatgpt.test.ts` around `sends mid-session reasoning effort switches`, and `packages/core/src/plugin/provider/chatgpt.ts`.
5. The existing sealed-reasoning retry around `driver.rs:1203` matches errors containing `reasoning`. Narrow it so a rejected `reasoning.effort` isn't treated as an unsupported `include`. Refresh capabilities and show an actionable choice for an unsupported effort; no silent substitution or repeated side effects. Never display opaque reasoning content.
6. Acceptance: observe actual JSON for two successive prompts with different effort, a tool continuation, Default, unsupported models and an account switch. Verify UI state and persisted choices agree with what was sent.

## 5. Tool audit and implementation work

Baseline verified in `crates/core/src/native_tools/mod.rs`: **nine** direct tools: `read_file`, `list_directory`, `glob`, `grep`, `git_status`, `git_diff`, `edit_file`, `create_file`, `run_command`. This counts the native model registry, not unrelated IDE buttons, external ACP functionality or every command a shell could run. Recheck at implementation time. OpenCode's plugin inventory lives under `packages/core/src/tool/plugin/`; `tool.ts` and `tool/model-policy.ts` determine exposure. Some plugins are optional, flagged or require a configured provider. Do not claim every session or model exposes all of them.

### A. Everyday coding parity — implement first

| Missing or partial capability | Reference under `tool/plugin/` | Required behavior |
| --- | --- | --- |
| Whole-file write and multi-file patch | `write.ts`, `edit.ts`, `patch.ts` | Add revision-aware whole-file replacement and structured `apply_patch` for hunks, creation, move and deletion. Preflight every path and hunk; handle partial failure truthfully. One aggregated decision if asked; none on default Build. Preserve existing literal edit support, diffs and undo. |
| Structured questions | `question.ts` | Reuse `Event::Ask`, `Command::Reply` and native form UI for single/multiple choices, custom text, cancellation and stable tool IDs. A question is not an edit permission. |
| Task progress | `todo.ts` | Persist a thread-local checklist; show progress while the agent works. Reuse the plan/status UI. No blocking approval for ordinary progress updates. OpenCode's todo feature can be opt-in. |
| Web fetch and web search | `webfetch.ts`, `websearch.ts` | Fetch bounded public HTTP(S) content with URL checks, redirects rechecked, deadlines, content extraction and citations. Search via a supported configured backend, return real links and snippets. Do not assume a ChatGPT subscription grants unrelated search APIs. Avoid leaking credentials or local network data. |
| Skills and project instructions | `skill.ts`, plus OpenCode project instruction loading | Discover applicable instructions and `SKILL.md` metadata, expose a skill loader, lazily include selected bodies, obey project trust and per-skill policy. Contents cannot change permissions. |
| Better shell and reads | `shell.ts`, `read.ts`, `glob.ts`, `grep.ts`, `cd.ts` | Compare line ranges, media/file support, large output retrieval, bounded logs, cancellation, working-directory changes and search behavior. Add gaps to current implementations rather than duplicate equivalent names. |
| Parallel independent reads | `tool.ts`, session runner and model policy | Permit bounded parallel safe reads when a step requests multiple independent calls. Preserve call IDs and deterministic result order. Serialize dependent actions, mutations and permission decisions. Stop must cancel outstanding jobs. |

### B. Agent workflows — implement on top of the same permissions

| Capability | Reference | Requirements |
| --- | --- | --- |
| Subagents | `subagent.ts`, `wait.ts`, `cancel.ts` | Independent child context, parent/child tool cards, typed results, join/cancel, bounded depth and concurrency. Explore can exist as a read-only **child role**, never a third composer mode. Children inherit equal or narrower permissions and the originating project/account; no implicit fan-out for simple tasks. |
| Session tools | `session-search.ts`, `cross-session.ts`, `session-interrupt.ts`, `opencode.ts` | Search/read eligible sessions, rename, create, prompt, interrupt or move at safe boundaries. Scope to authorized history and prevent cross-account/project leakage. Keep control distinct from shell execution. |
| Worktrees and model lookup | `opencode.ts` | Reuse Chat's existing project/worktree and model services for listing, creating, switching and removing worktrees and discovering enabled models. Never discard unrelated local work. |
| MCP integration | `mcp-resource.ts`, `mcp-events.ts`, core MCP registry | Reuse already configured integrations where possible. Discover tools/resources, translate schemas to provider-supported namespaces, list/read resources, surface availability and enforce tool-specific permissions. Local MCP execution is distinct from OpenAI-hosted connectors. |
| Background jobs | `wait.ts`, `cancel.ts`, `automation.ts` | Persist job identity, show progress, support cancel/wait and explicit user-requested schedules. Use Chat's process management where appropriate. Do not turn an ordinary shell invocation into unattended persistent access. |

### C. Conditional or specialized OpenCode capabilities

Inventory `artifact.ts`, `image-generate.ts`, `video-generate.ts`, `machine.ts`, `classify.ts`, `env-secret.ts`, `codemode-worker.ts`, `codemode-agents.ts` and model discovery in `opencode.ts`. These cover artifact management, media generation, connected machines, classification, secret references and programmable tool composition. Inspect the registrations and dependencies first. Add compatible features behind actual provider/runtime availability, not fake functions or a second JS runtime with unrestricted access to the host. Treat secret references as handles, never return secret values to the model. Do not assume this OAuth route supports hosted media generation or hosted MCP. Record any dependency, unsupported route or separate service needed for each remaining feature. No hidden paid fallback.

For every new tool: keep descriptions truthful, use supported namespaced definitions, validate typed arguments, enforce permissions before effects, stream bounded progress, persist matched call/result records, implement cancel/error paths and add a real fixture. Keep a capability matrix in the final report: **implemented and tested / implemented but live-unverified / blocked by named dependency / remaining**. The UI must not imply unsupported capabilities.

## 6. Acceptance and test plan

Update `crates/core/src/chatgpt/driver/tests/coding.rs`, tests in `driver.rs`, `api.rs`, `native_tools`, settings migration and `src/workspace/e2e.rs`. Rewrite outdated expectations for mandatory asks as **explicit ask-policy tests**, not simply deleted assertions. Use synthetic SSE and real disposable files/processes.

1. **Zero-click Build:** configure a test project with default policy. One prompt reads, edits two files, creates another, runs a failing test, repairs it and reruns. Assert actual on-disk results, diffs, command output, persisted intent/result pairs, zero routine `Event::Permission` and one final `TurnEnded`. Stop during a command still kills descendants.
2. **Policy:** verify last-match order, path normalization, `.env` exceptions, wildcard shell prefix, multiple resources, unparseable commands, prompted action vs auto action, rejection, durable allow across restart and revocation. Explicit deny beats a saved grant; grants never cross projects. A rejected edit cannot be rerouted via shell.
3. **Plan:** inspect and ask without mutation. Try fabricated edit, command wrapper, file-changing redirection and writable child tools. Switch to Build, preserve context, then implement on user instruction. Switch back while a prompt is pending and reject the stale answer.
4. **Migration and UI:** open existing settings and session history with custom ACP names. Verify one OpenAI provider, no forced login, exactly Build/Plan for project threads, no usage chip/buttons or blanket approval labels, correct account recovery and a functioning effort slider. Check long model names and small windows.
5. **Effort:** capture body values and switches, fallback after model change, Default omission, unsupported catalog entries, tool continuation, sealed-reasoning compatibility and restart.
6. **Tools:** test one meaningful end-to-end case per added capability including denial, missing dependency and cancellation. Check no duplicate tool execution after interrupted responses. Keep existing Claude Code and Codex ACP behavior intact.

From `/Users/brian/projects/chat`, run focused tests first, then `cargo test -p chat-core`, `cargo check -p chat`, `cargo test -p chat`, `cargo fmt --all -- --check`. Report unrelated failures without reformatting unrelated files. Run the desktop app on a disposable Git project and verify the real OpenAI-backed flow when an owner-authorized session is available. Include screenshots of the clean composer and effort picker where practical. Distinguish automated results from live verification.

**Finish by demonstrating:** select OpenAI and effort → Plan investigates → switch to Build → “implement it and run tests” → see changes and commands stream without routine approval clicks → review the diff → restart and retain settings. Name every tool still missing instead of declaring blanket parity.
