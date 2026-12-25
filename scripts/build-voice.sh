#!/bin/sh
# Builds the voice helper, chat-voice, into OUT_DIR.
#
# Usage: scripts/build-voice.sh OUT_DIR
#
# For `cargo run`, use `scripts/build-voice.sh target/debug`: Chat looks for
# chat-voice next to its own binary. build-app.sh puts it in Chat.app.
# Without swiftc this prints a note and builds nothing, and Chat hides the mic.
# If swiftc is there but the helper does not compile, this fails.
set -eu
out="${1:?usage: scripts/build-voice.sh OUT_DIR}"
source="$(dirname "$0")/../helpers/voice/main.swift"
if ! xcrun --find swiftc >/dev/null 2>&1; then
  printf 'swiftc not found: skipping the voice helper, so Chat will hide the mic.\n' >&2
  exit 0
fi
mkdir -p "$out"
xcrun swiftc -O -target arm64-apple-macos26.0 -o "$out/chat-voice" "$source"
