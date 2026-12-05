#!/bin/sh
# Xcode "Build Rust" phase: builds RustCPN for the device and puts the binary
# and the files staged in ios/Bundle/ (see stage.sh) into the app.
set -eu
# Cargo from rustup, wherever it was installed.
cd "$SRCROOT/.."
case "${PLATFORM_NAME:-iphoneos}" in
  iphonesimulator) TARGET=aarch64-apple-ios-sim ;;
  *) TARGET=aarch64-apple-ios ;;
esac
# Xcode's environment (SDKROOT and friends) would make build scripts that run
# on the Mac link against the iOS SDK; give cargo a clean one.
P="$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
env -i HOME="$HOME" PATH="$P" \
  cargo build --release --target "$TARGET" ${RUSTCPN_FEATURES:+--features "$RUSTCPN_FEATURES"}
APP="$TARGET_BUILD_DIR/$WRAPPER_NAME"
mkdir -p "$APP"
if [ -d ios/Bundle ]; then
  rsync -a --exclude .DS_Store ios/Bundle/ "$APP/"
fi
cp "target/$TARGET/release/rustcpn" "$APP/$EXECUTABLE_NAME"
