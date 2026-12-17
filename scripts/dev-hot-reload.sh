#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

dx="${CHAT_DIOXUS_CLI:-$(command -v dioxus-dx || printf dx)}"
case "$("$dx" --version 2>/dev/null || true)" in
  "dioxus 0.7.10"*) ;;
  *) printf '%s\n' 'Chat hot reload needs Dioxus CLI 0.7.10. Set CHAT_DIOXUS_CLI to its dx executable.' >&2; exit 1 ;;
esac

export CHAT_CONFIG_DIR="${CHAT_CONFIG_DIR:-$HOME/Library/Application Support/Chat Hot Reload}"
exec "$dx" serve --desktop --package chat --bin chat --features hot-reload --hot-patch \
  --addr 127.0.0.1 --open false --interactive false
