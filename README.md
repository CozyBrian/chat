<p align="center">
  <img src="assets/icon/AppIcon-painting.png" width="128" alt="Chat icon">
</p>

# Chat

A better vibecoding IDE.

Run `cargo run` for a dev build. To install on your Mac, `./scripts/install-app.sh`.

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
