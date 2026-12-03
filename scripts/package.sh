#!/usr/bin/env bash
# Builds an optimized ServoBrowser.app and packs it into target/dist/ServoBrowser-VERSION.dmg
# for testers to download.
#
# Usage: scripts/package.sh
#
# Environment:
#   SIGN_IDENTITY    codesigning identity. Default: the first "Developer ID Application"
#                    one, else ad hoc. An ad hoc signature carries no personal
#                    certificate; testers then open the app the first time via
#                    System Settings ▸ Privacy & Security ▸ Open Anyway.
#   NOTARY_PROFILE   notarytool keychain profile (default: servo-browser). With a
#                    Developer ID identity and this profile stored, the DMG is
#                    notarized and stapled, so it opens without any warning. Store it
#                    once with: xcrun notarytool store-credentials servo-browser
#
# The app runs on Apple Silicon with macOS 26 or newer (it uses Liquid Glass).

set -euo pipefail
cd "$(dirname "$0")/.."

VERSION="$(awk -F'"' '/^version *=/ { print $2; exit }' Cargo.toml)"
DIST="$PWD/target/dist"
STAGE="$DIST/stage"
APP="$STAGE/ServoBrowser.app"
DMG="$DIST/ServoBrowser-$VERSION.dmg"
IDENTITY="${SIGN_IDENTITY:-$(security find-identity -v -p codesigning | awk -F'"' '/Developer ID Application/ { print $2; exit }')}"
IDENTITY="${IDENTITY:--}"
NOTARY_PROFILE="${NOTARY_PROFILE:-servo-browser}"

# Source paths end up in the binary (panic messages, debug info); rewrite them so that
# the builder's home folder and user name don't ship. The separate target folder keeps
# these flags from invalidating the everyday builds.
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
export RUSTFLAGS="--remap-path-prefix=$CARGO_HOME_DIR=/cargo --remap-path-prefix=$PWD=/browser --remap-path-prefix=$HOME=/home"
export CARGO_TARGET_DIR="$PWD/target/dist-build"
cargo build --release
BUILT="$CARGO_TARGET_DIR/release/browser"
if strings -a "$BUILT" | grep -q "$HOME"; then
    echo "warning: $(strings -a "$BUILT" | grep -c "$HOME") strings still contain $HOME" >&2
fi

rm -rf "$STAGE" "$DMG"
mkdir -p "$APP/Contents/MacOS"
cp "$BUILT" "$APP/Contents/MacOS/browser"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>browser</string>
<key>CFBundleIdentifier</key><string>dev.local.servobrowser</string>
<key>CFBundleName</key><string>ServoBrowser</string>
<key>CFBundleDisplayName</key><string>Servo Browser</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$VERSION</string>
<key>CFBundleVersion</key><string>$VERSION</string>
<key>LSMinimumSystemVersion</key><string>26.0</string>
<key>LSArchitecturePriority</key><array><string>arm64</string></array>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST

# Notarization requires the hardened runtime and a secure timestamp.
SIGN=(codesign --force --sign "$IDENTITY")
if [ "$IDENTITY" != - ]; then SIGN+=(--timestamp); fi
"${SIGN[@]}" --options runtime --entitlements scripts/entitlements.plist \
    --identifier dev.local.servobrowser "$APP"
codesign --verify --strict "$APP"

ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -volname "Servo Browser $VERSION" -srcfolder "$STAGE" -format ULFO -ov "$DMG"
rm -rf "$STAGE"

if [ "$IDENTITY" = - ]; then
    echo "Signed ad hoc, not notarized: Gatekeeper blocks the app until the tester allows it." >&2
else
    "${SIGN[@]}" "$DMG"
    if xcrun notarytool history --keychain-profile "$NOTARY_PROFILE" > /dev/null 2>&1; then
        xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
        xcrun stapler staple "$DMG"
        spctl --assess --type open --context context:primary-signature -v "$DMG"
    else
        echo "No notarytool profile \"$NOTARY_PROFILE\": signed but not notarized." >&2
    fi
fi

echo "$DMG ($(du -h "$DMG" | cut -f1))"
