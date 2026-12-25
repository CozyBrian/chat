#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
# gpui-kit is a submodule that a plain clone leaves empty. Fetch it then, but leave an
# existing checkout alone so a fork commit not yet recorded here isn't rolled back.
# Sync first: a clone that tried before .gitmodules moved to HTTPS kept the old
# SSH URL in .git/config, which fails without a GitHub SSH key.
if [ ! -e vendor/gpui-kit/.git ]; then
  git submodule sync --recursive
  git submodule update --init --recursive
fi
mode="${CHAT_BUILD_MODE:-release}"
case "$mode" in
  debug) cargo build --locked ;;
  release) cargo build --release --locked ;;
  *) printf "Unknown build mode: %s\n" "$mode" >&2; exit 1 ;;
esac
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
app="build/Chat.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "target/$mode/chat" "$app/Contents/MacOS/chat"
scripts/build-voice.sh "$app/Contents/MacOS"
icon_key=""
if [ -f assets/AppIcon.icns ]; then
  cp assets/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
  icon_key="<key>CFBundleIconFile</key><string>AppIcon</string>"
fi
extensions=""
for ext in rs toml ts tsx mts cts js jsx mjs cjs go mod py pyi rb swift kt kts java scala c h cc cpp cxx hpp hh m mm cs fs zig lua sh bash zsh fish \
  md mdx json jsonc json5 yaml yml css scss sass less html htm vue svelte astro sql graphql gql proto lock env ini cfg conf \
  ex exs erl hrl hs ml mli dart php nix tf hcl dockerfile make cmake gradle vim el clj cljs edn r jl sol txt log diff patch; do
  extensions="$extensions      <string>$ext</string>
"
done
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>chat</string>
<key>CFBundleIdentifier</key><string>uk.co.degreat.Chat</string>
<key>CFBundleName</key><string>Chat</string>
<key>CFBundleDisplayName</key><string>Chat</string>
$icon_key
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSMicrophoneUsageDescription</key><string>Chat listens only while you're dictating a prompt.</string>
<key>CFBundleDocumentTypes</key>
<array>
  <dict>
    <key>CFBundleTypeName</key><string>Source code and text</string>
    <key>CFBundleTypeRole</key><string>Viewer</string>
    <key>LSHandlerRank</key><string>Alternate</string>
    <key>LSItemContentTypes</key>
    <array>
      <string>public.text</string>
      <string>public.plain-text</string>
      <string>public.source-code</string>
      <string>public.script</string>
      <string>public.shell-script</string>
      <string>public.json</string>
      <string>public.xml</string>
      <string>public.yaml</string>
      <string>net.daringfireball.markdown</string>
    </array>
  </dict>
  <dict>
    <!-- Kinds macOS has no type for (Rust, TOML, TSX, ...), by extension. -->
    <key>CFBundleTypeName</key><string>Source file</string>
    <key>CFBundleTypeRole</key><string>Viewer</string>
    <key>LSHandlerRank</key><string>Alternate</string>
    <key>CFBundleTypeExtensions</key>
    <array>
$extensions
    </array>
  </dict>
</array>
</dict></plist>
PLIST
# macOS remembers privacy grants (Documents, Screen Recording, ...) by the
# app's signature. An ad-hoc signature is just a hash of this build, so every
# update would look like a new app and ask again. A real identity keeps the
# grants across builds. In order: CHAT_SIGN_IDENTITY if set, else the identity
# saved by `install-app.sh --choose-identity` (if still in the keychain), else
# the first Developer ID or Apple Development certificate.
saved_identity_file=".signing-identity"
identity="${CHAT_SIGN_IDENTITY:-}"
identities=$(security find-identity -v -p codesigning 2>/dev/null || true)
if [ -z "$identity" ] && [ -f "$saved_identity_file" ]; then
  saved=$(tr -d '[:space:]' < "$saved_identity_file")
  if [ -n "$saved" ] && printf '%s\n' "$identities" | grep -qF "$saved"; then
    identity="$saved"
  else
    printf 'Saved signing identity %s is no longer in the keychain; run install-app.sh --choose-identity to pick another.\n' "$saved" >&2
  fi
fi
if [ -z "$identity" ]; then
  for kind in "Developer ID Application" "Apple Development"; do
    identity=$(printf '%s\n' "$identities" | sed -n "s/.*\"\($kind: .*\)\"/\1/p" | head -n 1)
    [ -n "$identity" ] && break
  done
fi
if [ -z "$identity" ]; then
  identity="-"
  printf 'No signing identity found: signing ad hoc, so macOS will ask for permissions again after each update.\n' >&2
fi
codesign --force --deep --sign "$identity" "$app"
printf 'Built %s (signed by %s)\n' "$app" "$identity"
