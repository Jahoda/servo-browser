#!/usr/bin/env bash
# Builds the browser, wraps it in target/ServoBrowser.app and (re)starts it with the
# debug socket enabled. Output (stdout and stderr) goes to target/browser.log.
#
# Usage: scripts/dev.sh [--release] [--unpinned] [URL or search terms]
#   --release    optimized build with LTO (slow to build; for measuring speed)
#   --unpinned   start with the sidebar unpinned
#
# Environment:
#   BROWSER_PASSWORD_STORE=memory   keep passwords in memory (fake test logins; no
#                                   Keychain, no Touch ID)
#   BROWSER_HISTORY=PATH            use this history file instead of the real one
#   SIGN_IDENTITY                   codesigning identity; default: the first "Apple
#                                   Development" one. A stable signature lets the
#                                   Keychain trust each new build without asking.
#
# Talk to the running app with scripts/debug.sh.

set -euo pipefail
cd "$(dirname "$0")/.."

PROFILE=debug
if [ "${1:-}" = "--release" ]; then
    PROFILE=release
    shift
fi
if [ "$PROFILE" = release ]; then cargo build --release; else cargo build; fi

APP="$PWD/target/ServoBrowser.app"
BIN="$APP/Contents/MacOS/browser"
LOG="$PWD/target/browser.log"
SOCKET="$PWD/target/debug.sock"

# A bundle gives the app a stable identity for macOS (permissions, Dock, focus).
mkdir -p "$APP/Contents/MacOS"
cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>browser</string>
<key>CFBundleIdentifier</key><string>dev.local.servobrowser</string>
<key>CFBundleName</key><string>ServoBrowser</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST

# Stop a running instance (from this bundle or an older one) and wait for it to exit.
pkill -f 'ServoBrowser.*\.app/Contents/MacOS/browser' || true
for _ in $(seq 50); do
    pgrep -f 'ServoBrowser.*\.app/Contents/MacOS/browser' > /dev/null || break
    sleep 0.1
done

cp "target/$PROFILE/browser" "$BIN"
IDENTITY="${SIGN_IDENTITY:-$(security find-identity -v -p codesigning | awk '/Apple Development/ { print $2; exit }')}"
if [ -z "$IDENTITY" ]; then
    echo "No Apple Development identity: signing ad hoc; the Keychain will ask again after each build." >&2
    IDENTITY=-
fi
codesign --force --sign "$IDENTITY" --identifier dev.local.servobrowser "$APP" 2> /dev/null

rm -f "$SOCKET"
: > "$LOG"
ENV=(--env "BROWSER_DEBUG=$SOCKET")
for name in BROWSER_PASSWORD_STORE BROWSER_HISTORY; do
    if [ -n "${!name:-}" ]; then
        ENV+=(--env "$name=${!name}")
    fi
done
open -n "$APP" --stdout "$LOG" --stderr "$LOG" "${ENV[@]}" --args "$@"

# Wait until the debug socket is up, so that scripts/debug.sh works right away.
for _ in $(seq 100); do
    [ -S "$SOCKET" ] && break
    sleep 0.1
done
if [ -S "$SOCKET" ]; then
    echo "Running. Log: $LOG, debug socket: $SOCKET"
else
    echo "The app did not open its debug socket; see $LOG" >&2
    exit 1
fi
