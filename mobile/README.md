# Chat for iPhone and iPad

A SwiftUI companion that reaches Chat on your Mac over [iroh](https://iroh.computer):
phone and Mac dial each other by public key, end-to-end encrypted, directly when
they can see each other and through a relay when they can't. Relays only see
ciphertext.

The phone can browse projects and threads, read transcripts, send messages, start
threads, stop turns, answer permission requests and answer the agent's questions.
Pictures and videos a message points at (screenshots, screen recordings) show
under it and open full screen; the Mac sends only files a transcript names, each
on its own stream, and a download that breaks off resumes. Going the other way, the
paperclip in a composer attaches photos, videos, files or what's been copied, and on iPad
files can be dropped anywhere on a thread (or the new-thread sheet). Each one goes to the
Mac as soon as it's picked, on a stream of its own, and is kept where pasted images are
(pictures the agent takes in the images folder, so they reach it as images; HEIC and very
large photos are redrawn as JPEG first). The message then names them, and they show as
chips, as if dropped on the Mac. It can't change a thread's mode,
model or effort; raising what an agent may do stays on the Mac.

On iPad (and any window wide enough for a regular size class) it lays out as a split view:
projects in the sidebar, the chosen project's threads beside them, the thread filling the
rest, with the context panel as an inspector column on the right. Narrower windows (Slide
Over, a thin Split View) fall back to the iPhone's one-screen-at-a-time stack, and resizing
between the two keeps the open project and thread. With a hardware keyboard, ⌘↩ sends,
⌘. stops, ⌘N starts a thread and ⌥⌘I toggles the context panel.

## Build

1. `./scripts/build-bridge.sh` builds the Rust iroh client (`bridge/`) into
   `ChatBridge.xcframework`. Run it again whenever `bridge/` changes; Xcode doesn't
   run it. The project's "Check ChatBridge header" build phase stops the build with
   an error when the xcframework is missing or its header differs from
   `bridge/include/chat_bridge.h`, and warns when `bridge/src/lib.rs` is newer than
   the xcframework.
2. Open `Chat.xcodeproj`, pick your team under Signing (and a bundle id of your own),
   then run on a device or simulator.

## Pair

On the Mac, click the phone icon above Settings on the projects rail, turn remote
access on and choose **Pair device…**. Scan the QR code from the app (or with the
Camera app), check both screens show the same six digits, and accept on the Mac.
Paired phones are listed in the same popover, where they can be removed.

A phone can pair with several Macs: tap the Mac's name at the top of Projects to
switch, or choose **Add Mac…** from it. One Mac is connected at a time;
the app reopens on the last one used.

The Mac keeps its secret key in the login Keychain ("Chat Remote Access") and the
paired devices, which are only public keys, in `remote.json` in Chat's settings
folder. With `CHAT_CONFIG_DIR` set (tests, throwaway settings) the key stays in that
folder's `remote.json` instead. The phone keeps its key and the Mac in its Keychain.

## Layout

- `Chat/`: the SwiftUI app.
- `bridge/`: the iroh client behind a small C ABI (`bridge/include/chat_bridge.h`).
  The header is generated: `bridge/build.rs` runs cbindgen (configured in
  `bridge/cbindgen.toml`) on every `cargo build`, so don't edit it by hand. Change
  `src/lib.rs` (the `extern "C"` functions, the `EVENT_*` constants, which become
  `CHAT_EVENT_*`) and commit the regenerated header with it. `build-bridge.sh` says
  loudly when the header changed; `build-bridge.sh --check` fails instead, for CI.
  `cargo run --example probe -- <mac-id> [secret]` dials a Mac from the terminal.
- `design.html`: the screens as designed.
- The Mac side is `crates/core/src/remote.rs` (transport) and `src/workspace/remote.rs`
  (who's let in, what they see, the devices popover).

## Trying it without a camera

Debug builds read these at launch: `CHAT_PAIR_URL` pairs from a link (adding a Mac
if one is paired), `CHAT_SWITCH_TO` starts on the paired Mac whose id begins with it,
`CHAT_RESET_MACS` forgets every Mac, `CHAT_OPEN_PROJECT` / `CHAT_OPEN_THREAD`
open a screen, and `CHAT_OPEN_PANEL` (with `CHAT_PANEL_TAB=changes`) opens a thread's
context panel. They also note what happened in the app's `Documents/debug.log`. With the simulator:
`SIMCTL_CHILD_CHAT_PAIR_URL='chat-remote://pair?…' xcrun simctl launch booted dev.chat.remote`.
