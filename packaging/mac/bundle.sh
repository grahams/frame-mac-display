#!/bin/sh
# Build "Frame Display.app" from the release binary.
#   SIGN_IDENTITY="Apple Development: …" packaging/mac/bundle.sh   (default: ad-hoc "-")
#   SIGN_KEYCHAIN=path   optional keychain holding the identity (e.g. a dev-only one)
# Sign with a stable identity during development: macOS ties the Screen Recording and
# Accessibility permissions to the signature, so ad-hoc builds lose them on every rebuild.
set -eu
cd "$(dirname "$0")/../.."
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release -p frame-display-mac
APP="target/Frame Display.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
sed "s/VERSION/$VERSION/g" packaging/mac/Info.plist > "$APP/Contents/Info.plist"
cp target/release/frame-display-mac "$APP/Contents/MacOS/"

# Icons: AppIcon.icns from the 1024 px master (drawn by packaging/icon/make_icon.py).
ICONSET=target/AppIcon.iconset
rm -rf "$ICONSET"; mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s packaging/icon/icon_1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) packaging/icon/icon_1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
cp packaging/icon/StatusIcon.png "$APP/Contents/Resources/"
codesign --force --timestamp=none ${SIGN_KEYCHAIN:+--keychain "$SIGN_KEYCHAIN"} --sign "${SIGN_IDENTITY:--}" \
  --identifier io.github.roylet.frame-display "$APP"
codesign --verify --verbose=1 "$APP"
echo "built $APP ($VERSION)"
