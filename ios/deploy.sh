#!/bin/sh
# Builds, signs and installs RustCPN on a connected iPhone or iPad.
# Usage: RUSTCPN_TEAM=TEAMID [RUSTCPN_BUNDLE_ID=id] ios/deploy.sh [DEVICE]
# DEVICE is a name or UDID from `xcrun devicectl list devices`; without it the
# app is only built. Stage the data to bundle first with ios/stage.sh.
set -eu
DIR="$(cd "$(dirname "$0")" && pwd)"
: "${RUSTCPN_TEAM:?set RUSTCPN_TEAM to your Apple developer team ID}"
BUNDLE_ID="${RUSTCPN_BUNDLE_ID:-rustcpn.$(echo "$RUSTCPN_TEAM" | tr 'A-Z' 'a-z')}"
APP="$DIR/build/Build/Products/Release-iphoneos/RustCPN.app"
# The Rust phase replaces the binary behind Xcode's back; start from an empty
# app so Xcode always signs it again.
rm -rf "$APP"
xcodebuild -project "$DIR/RustCPN.xcodeproj" -scheme RustCPN -configuration Release \
  -destination 'generic/platform=iOS' -derivedDataPath "$DIR/build" -allowProvisioningUpdates \
  DEVELOPMENT_TEAM="$RUSTCPN_TEAM" PRODUCT_BUNDLE_IDENTIFIER="$BUNDLE_ID" build -quiet
codesign -v --strict "$APP"
echo "built $APP"
if [ $# -gt 0 ]; then
  xcrun devicectl device install app --device "$1" "$APP"
  xcrun devicectl device process launch --device "$1" "$BUNDLE_ID"
fi
