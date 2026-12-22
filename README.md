<p align="center">
  <img src="assets/icon/AppIcon-painting.png" width="128" alt="Chat icon">
</p>

# Chat

A better vibecoding IDE.

Clone with `git clone --recurse-submodules` (or run `git submodule update --init` in an existing clone), since the patched gpui-kit lives in the `vendor/gpui-kit` submodule. Then run `cargo run` for a dev build. To install on your Mac, `./scripts/install-app.sh`.

On Windows, install [Rust](https://rustup.rs), [Git](https://git-scm.com/download/win), [Node.js](https://nodejs.org) and Visual Studio Build Tools with "Desktop development with C++" (on an ARM64 PC, also [LLVM](https://llvm.org) for clang), then run `.\scripts\install-windows.ps1` from PowerShell. Off the Mac, ⌘ shortcuts are on Ctrl; in a terminal, Ctrl and a letter goes to the shell, and copy and paste are Ctrl Shift C and V.

> The app is signed with a code-signing certificate from your keychain so macOS keeps its permission grants across updates. If you have more than one, run `./scripts/install-app.sh --choose-identity` once to pick which to use; the choice is saved to `.signing-identity` (gitignored). `CHAT_SIGN_IDENTITY` overrides it for a single build.

![Chat screenshot](assets/screenshot.png)
