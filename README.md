<p align="center">
  <img src="assets/icon/AppIcon-painting.png" width="128" alt="Chat icon">
</p>

# Chat

A better vibecoding IDE.

Clone with `git clone --recurse-submodules` (or run `git submodule update --init` in an existing clone), since the patched gpui-kit lives in the `vendor/gpui-kit` submodule. Then run `cargo run` for a dev build. To install on your Mac, `./scripts/install-app.sh`.

On Windows, install [Rust](https://rustup.rs), [Git](https://git-scm.com/download/win), [Node.js](https://nodejs.org) and Visual Studio Build Tools with "Desktop development with C++" (on an ARM64 PC, also [LLVM](https://llvm.org) for clang), then run `.\scripts\install-windows.ps1` from PowerShell. Off the Mac, ⌘ shortcuts are on Ctrl; in a terminal, Ctrl and a letter goes to the shell, and copy and paste are Ctrl Shift C and V.

### OpenAI on your own ChatGPT plan

Pick **OpenAI** from the agent menu by the composer, then **Continue with ChatGPT**
(there, or in **Settings → OpenAI**). You sign in and approve it in your browser,
and OpenAI threads then send their messages to OpenAI on your ChatGPT plan,
counting against its limits. No API key, Codex CLI or other install is involved.

- The composer reads `OpenAI · model · effort` and, in a project, **Build** or
  **Plan**. The model and the reasoning effort are picked separately; effort is
  offered only for models whose catalog entry lists levels, and **Default** sends
  nothing about effort at all.
- **Build** and **Plan** work as OpenCode's agents do: each is a set of
  permission rules. Build adds nothing to your rules, so by default it reads,
  edits and runs commands without stopping to ask, shows each change as a diff
  and each command with its output, and can be stopped at any time (⌘.). Plan
  denies edits to the project (it may write plan files in a Chat-owned plans
  folder when you ask for one) and is told to explore and plan, not implement;
  its commands follow your rules like Build's. Switching between them keeps the
  thread. A thread outside any project is a conversation with no tools.
- What OpenAI threads may do unasked is set by permission rules in **Settings →
  Permissions**: an action (`read`, `edit`, `shell`, `external_directory`, an MCP
  tool's name, …), a pattern and an effect (`allow`, `ask`, `deny`), for all
  projects, for one, or for one mode. The last rule that matches decides, and a
  mode's rules come last, so `shell * ask` for Plan alone makes Plan ask before
  every command. The defaults allow everything inside the project and ask
  before reading `.env` files. To be asked before every command, add
  `shell * ask`; to review every edit, `edit * ask`. A question offers **Allow
  once**, **Allow always** (saved for that project, and listed in Settings to
  revoke) and **Reject**. Reject ends the turn there, as in OpenCode. A rule that
  denies wins over a saved approval.
- Chat runs these tools itself, natively: no Codex CLI, OpenCode or other agent
  process is started. A command runs as you, with your access to the Mac: the
  project folder is where it starts, not a sandbox. A script handed to `sh -c`
  is checked against the rules command by command.
- Its tools: read, list, glob and grep the project; Git status and diffs; edit,
  write, create and multi-file patch (`apply_patch`: add, update, move, delete,
  applied whole or not at all); run commands, and page or search a long
  command's full output; run a dev server or watcher in the background
  (`run_command` with `background`; `command_output` reads what it prints as it
  runs, `wait` holds until one ends, `stop_job` ends it and everything it
  started; at most four per thread, and all of them stop when Chat quits); ask
  you structured questions; keep a checklist that shows as the thread's plan;
  fetch public web pages; search the web; load the project's skills
  (`.claude/skills`, `.agents/skills`, `.opencode/skills`, and your own in
  `~/.claude/skills` and `~/.agents/skills`); hand an investigation to a
  read-only subagent; use Chat's thread tools (list, read, message, start or
  hand off to other threads), its browser and canvas (with screenshots the model
  can see), and `set_worktree`, under the same rules as any other agent; and use
  your MCP servers' tools and resources. The project's `AGENTS.md` (or
  `CLAUDE.md`) is sent as its instructions. Independent reads in one reply run
  side by side.
- Web search works as OpenCode's does, through Exa's public search endpoint,
  which needs no account (an `EXA_API_KEY` in Chat's environment is used if
  set). Only the query is sent. The first search asks whether to allow web
  search at all; the answer is kept, and can be changed under **Settings →
  Permissions → Web search**. Off takes the tool away whatever the rules say.
- MCP servers: OpenAI threads use the servers configured for Claude Code
  (`~/.claude.json`, user-wide and per project), for OpenCode
  (`~/.config/opencode/opencode.json`), and Chat's own, added under **Settings →
  MCP** (stdio commands or HTTP URLs, with `${VAR}` expansion). A repository's
  `.mcp.json` is used only once you approve it there. Servers start when an
  OpenAI thread needs them and, as in OpenCode, each tool is a permission
  action named `<server>_<tool>`: a rule for `github_*` covers all of a server
  named `github`, and the rule editor lists each server.
- An applied edit can be taken back with **Undo** on its card, as long as its
  files are still as the edit left them.
- What the model reads from the project, and what its commands print, is sent to
  the ChatGPT account in use. Tools stay inside the project's folders, skip Git's
  own folder, and never open private keys and credential stores.
- The sign-in is kept in the macOS Keychain. Each thread's history is kept on this
  Mac and sent with each message, since OpenAI stores none of it.
- **Settings → OpenAI** lists the accounts you have signed in to and which one is
  in use, and has **Reconnect** and **Sign out**.

This uses OpenAI's "Sign in with ChatGPT" for locally run, open-source apps, which
is in preview.

### Voice dictation

On an Apple silicon Mac with macOS 26 or later, press **⌃Space** or click the
mic in the composer and speak your prompt. The words show as you talk;
**Return** or the tick puts them in the composer, **Esc** throws them away, and
nothing is sent until you send it. A small Swift helper, `chat-voice`, turns
speech into text on the Mac with Apple's SpeechAnalyzer, and runs only while
you dictate. If Handy is installed with a downloaded model, Chat can use its
local models instead (**Settings → Chat → Voice**). `install-app.sh` builds the
helper into Chat.app; for `cargo run`, run `scripts/build-voice.sh target/debug`
first. Without Xcode's `swiftc`, the mic is hidden.

### Project servers

Open **Servers** in the right sidebar, or press **⌘5**. Chat finds `dev`, `start`,
`serve`, `preview`, and `server` scripts in project packages, including variants
such as `dev:web`. Start a command, view its recent output, and open its detected
ports in Chat’s browser. Managed servers keep running when you switch tabs or
projects.

To add a server that uses another command, put a `.chat/servers.json` file in a
project folder and click the refresh icon. Each entry is a name and a foreground shell
command run from that folder.

```json
{
  "Docs": "python3 -m http.server 8000"
}
```

### Experimental desktop hot reload

Run `./scripts/dev-hot-reload.sh` with Dioxus CLI 0.7.10.
The launcher looks for `dioxus-dx` or `dx` on `PATH`. You can also set
`CHAT_DIOXUS_CLI` to the executable. The hot-reload build uses a separate
`Chat Hot Reload` settings directory by default.

Save a compatible Rust change in the desktop workspace (for example, the
sidebar, composer, terminal, Git panel, or preferences). A successful patch prints
`Chat applied a hot patch` and redraws the open windows in the same process.
Keep changes to live types layout-compatible: adding, removing, or reordering
fields requires restarting the dev session. A patch does not rerun startup code
or replace a task already executing old code. Build configuration and the
separate iOS companion are outside the desktop hot-reload session. The Dioxus
CLI can fall back to a full rebuild and relaunch when it cannot link a patch.

> The app is signed with a code-signing certificate from your keychain so macOS keeps its permission grants across updates. If you have more than one, run `./scripts/install-app.sh --choose-identity` once to pick which to use; the choice is saved to `.signing-identity` (gitignored). `CHAT_SIGN_IDENTITY` overrides it for a single build.

![Chat screenshot](assets/screenshot.png)
